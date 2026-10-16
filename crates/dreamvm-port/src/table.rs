//! `PortTable`: per-scheduler registry of open ports.
//!
//! The table is a plain scheduler-owned `HashMap<u64, Port>` with no concurrent
//! access. The key is a compact numeric ID derived only after a [`DreamPort`]
//! has been validated against this table's [`VmIdentityDomain`]. Retained port,
//! owner, and monitor identities remain DREAM wrappers so they preserve their
//! VM provenance across distribution activation.
//!
//! ## Owner-exit handling
//!
//! Process-death signals follow the original Port link cohort to the table's
//! Home. Connected ownership alone does not grant a link or a close. Accepted
//! close withdraws that exact Port and retains its displaced sources until
//! callback completion and retirement outside registry guards.
//!
//! The port owner is stored as a [`DreamPid`]. Its canonical BEAM projection
//! still comes from `erly-symbols`, but the retained wrapper carries the
//! authority needed for local routing and follows the VM's wire identity.
//!
//! ## Message delivery
//!
//! `PortTable::drain_port_messages` collects pending messages from all open
//! ports and returns them as `(DreamPort, DreamPid, PortMessage)` triples. The
//! caller (scheduler) converts each to a mailbox term and delivers to the owner.

#[path = "inet_async.rs"]
mod inet_async;
#[path = "linked_datagram_connect.rs"]
mod linked_datagram_connect;
pub use linked_datagram_connect::PreparedLinkedDatagramConnect;

pub use inet_async::{PendingClassicAsyncIo, PreparedLinkedInetControl};

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use dreamvm_bif_inet::{
    InetDriverBindEffectResult, InetDriverBindError, InetDriverBindRequest, InetDriverGetoptsError,
    InetDriverListenEffectResult, InetDriverListenError, InetDriverListenRequest,
    InetDriverNameError, InetDriverOpenError, InetDriverPort, PreparedInetDriverOpen,
    PreparedInetDriverSetopts,
};

use dreamvm_resources::env_store::EnvStore;
use dreamvm_resources::io_accounting::IoAccounting;
use tokio::sync::Notify;

use dreamvm_term::OwnedTerm;

use dreamvm_term::{
    AtomIndex, Pid as DreamPid, Port as DreamPort, Ref as DreamRef, VmIdentityDomain,
};

use crate::ip_tracer::IpTracerPort;
use crate::port::{Port, PortConfig, PortDeliverySignals, PortMessage, PortWrite};
use crate::port_id::PortIdGenerator;

use crate::port_id::SelectedPortLiveReservation;
use crate::ram_file::RamFilePort;

/// A port-table operation received an identity without authority in this VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortIdentityError {
    /// A process identity was External or belonged to another VM domain.
    NonLocalPid,
    /// A port identity was External or belonged to another VM domain.
    NonLocalPort,
    /// A reference was External or belonged to another VM domain.
    NonLocalRef,
    /// Exact selected operation storage could not be reserved before mutation.
    Storage,
}

impl fmt::Display for PortIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let identity = match self {
            Self::NonLocalPid => "pid",
            Self::NonLocalPort => "port",
            Self::NonLocalRef => "reference",
            Self::Storage => return f.write_str("port operation storage is unavailable"),
        };
        write!(f, "{identity} is not owned by this VM")
    }
}

impl std::error::Error for PortIdentityError {}

/// Current metadata shared by the public port-info and ownership operations.
#[derive(Clone, Debug)]
pub struct PortInfoSnapshot {
    /// VM-owned port identity.
    pub id: DreamPort,
    /// Process currently connected to the port.
    pub owner: DreamPid,
    /// Whether that owner is still linked to the port.
    ///
    /// `open_port` links them; `erlang:unlink(Port)` drops the link, and
    /// `port_info(Port, links)` then answers `[]` as OTP's does.
    pub owner_linked: bool,
    /// Driver or spawned-command name.
    pub name: String,
    /// Bytes delivered from the port to BEAM.
    pub input_bytes: u64,
    /// Bytes delivered from BEAM to the port.
    pub output_bytes: u64,
    /// Bytes waiting in the port's output queue.
    pub queue_bytes: u64,
    /// Child OS pid for spawned ports.
    pub os_pid: Option<u32>,
}

/// Allocation-complete authority for one destructive port close.
///
/// The table reserves every pending monitor-DOWN slot before this value is
/// returned. Its commit path removes the port and appends the exact monitor
/// cohort without further vector growth.
#[doc(hidden)]
#[must_use = "a prepared port close must commit or retire before table mutation"]
pub struct PreparedPortClose<'table> {
    table: &'table mut PortTable,
    port: DreamPort,
    owner: DreamPid,
    links: Vec<DreamPid>,
    deliver_closed: bool,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    accept_sources: Vec<ClassicAsyncAcceptState>,
}

/// Allocation-complete authority for one selected port monitor target half.
#[doc(hidden)]
#[must_use = "a prepared port monitor must commit before releasing table authority"]
pub struct PreparedPortMonitor<'table> {
    table: &'table mut PortTable,
    port_id: u64,
    new_cohort: Option<Vec<PortMonitor>>,
}

/// Allocation-complete immediate `noproc` DOWN for one absent port monitor.
#[doc(hidden)]
#[must_use = "a prepared immediate port DOWN must commit before releasing table authority"]
pub struct PreparedPortMonitorNoproc<'table> {
    table: &'table mut PortTable,
    down: PortMonitorDown,
}

/// Borrowing selected teardown of one port-monitor target half.
#[doc(hidden)]
#[must_use = "a prepared port demonitor must commit before releasing table authority"]
pub struct PreparedPortDemonitor<'table> {
    table: &'table mut PortTable,
    port_id: Option<u64>,
    monitor_position: Option<usize>,
    pending_down_position: Option<usize>,
}

/// Reserved identity and table slot for one selected lexical `open_port/2`.
///
/// The port identity is available to the upper process-term transaction before
/// any child, descriptor wrapper, listener, or in-VM driver becomes live. The
/// guard keeps the exact table borrowed between reservation and host
/// preparation, so the reserved slot cannot be consumed by an interleaving
/// open.
#[doc(hidden)]
#[must_use = "a prepared port-open identity must prepare or release its table borrow"]
pub struct PreparedPortOpenIdentity<'table> {
    table: &'table mut PortTable,
    port: DreamPort,
    owner: DreamPid,
    target: crate::ResidentPortOpen,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: Option<SelectedPortOpenSlotCredit>,
}

/// Host-complete but unpublished selected port open.
///
/// Construction may spawn a child or bind a listener, but this carrier is
/// created only after the upper frame has prepared the exact destination and
/// lexical continuation. Commit only inserts into a pre-reserved table slot.
#[doc(hidden)]
#[must_use = "a host-complete port open must commit or retire unpublished"]
pub struct PreparedPortOpenCommit<'table> {
    table: &'table mut PortTable,
    port: DreamPort,
    owner: DreamPid,
    slot: PreparedPortOpenSlot,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: Option<SelectedPortOpenSlotCredit>,
}

/// The original listener accept source before its canonical result is published.
/// This holder owns no mailbox terms; its pending child seat remains unpublished.
#[doc(hidden)]
#[must_use = "an async accept must publish or roll back its original admission"]
pub struct PendingClassicAsyncAccept {
    listener: DreamPort,
    reference: u16,
    caller: DreamPid,
    directory: Arc<dreamvm_process::PidDirectory>,
    generation: dreamvm_process::DirectoryGeneration,
    admission: PreparedClassicPortAdmission,
    route: dreamvm_bif_inet::ClassicBirthRegistry,
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    delivery: Option<dreamvm_process::PreparedResidentSignalDelivery>,
    runtime: tokio::runtime::Handle,
    state: ClassicAsyncAcceptState,
    completion_credit: Option<PendingPortDeliveryCredit>,
    wake: Arc<ClassicAsyncAcceptWake>,
}

enum ClassicAsyncAcceptState {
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
struct ClassicAsyncAcceptWake {
    nominated: std::sync::atomic::AtomicBool,
    notify: Arc<Notify>,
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
    fn bind(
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
struct ClassicPortOperations {
    // Fallibly admitted storage for the sole passive IO operation, never a
    // second queue. Length is at most one; pop preserves retry capacity.
    io: Vec<PendingClassicAsyncIo>,
    retired_io: Option<inet_async::ClassicIoWait>,
    next_reference: u16,
    operations: Vec<PendingClassicAsyncAccept>,
    reserved: Arc<AtomicUsize>,
}

/// One reserved seat in the original listener operation cohort.
#[doc(hidden)]
#[must_use = "retain the original accept seat until install or cancellation"]
pub struct PreparedClassicAsyncAcceptSlot {
    table: Arc<Notify>,
    listener: DreamPort,
    reference: u16,
    reserved: Arc<AtomicUsize>,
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
    slot: PreparedClassicAsyncAcceptSlot,
    operation: PendingClassicAsyncAccept,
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
enum ClassicPortSeat {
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
    accepts: Option<ClassicPortOperations>,
    table_identity: Arc<Notify>,
    key: u64,
    port: DreamPort,
    owner: DreamPid,
    live_reservation: Option<SelectedPortLiveReservation>,
    staged_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    staged_backend_data: Option<OwnedTerm>,
    retired_backend_data: Option<OwnedTerm>,
    membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
    deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    activity_source: dreamvm_resources::port_profile::PortActivitySource,
    birth_activity: Arc<dreamvm_resources::port_profile::PortActivityToken>,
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

/// One selected encoded trace reserved against a live IP tracer.
#[doc(hidden)]
#[must_use = "a prepared IP trace must commit or retire"]
pub struct PreparedSelectedIpTrace<'table> {
    tracer: &'table mut IpTracerPort,
    frame: crate::ip_tracer::PreparedEncodedIpTrace,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedSelectedIpTrace<'_> {
    /// Publish the complete ETF frame or OTP drop notice without allocation.
    pub fn commit(self) -> bool {
        let _ = self.profile_activity.activate();
        self.frame.commit(self.tracer)
    }
}

/// One fully admitted ordered IP trace fanout. It retains no port-table borrow,
/// so the caller can prepare a send payload before committing the frozen trace
/// batch under that same scheduler owner. No queue changes until commit.
#[doc(hidden)]
#[must_use = "a prepared IP trace batch must commit or retire"]
pub struct PreparedSelectedIpTraceBatch {
    // Built in reverse by popping input; commit restores source order.
    entries: Vec<PreparedSelectedIpTraceBatchEntry>,
}

/// The only port-table capability lent while a prepared command is pending.
/// It publishes admitted trace batches without exposing driver replacement,
/// file mutation, or new command preparation.
#[doc(hidden)]
pub struct SelectedTracePortCommit<'table> {
    table: &'table mut PortTable,
}

/// One completely admitted ordered trace fanout to local OS, RAM, and IP ports.
/// It owns each ETF source until commit and holds no port-table borrow.
#[doc(hidden)]
#[must_use = "a prepared trace port batch must commit or retire"]
pub struct PreparedSelectedTracePortBatch {
    // Built in reverse by popping input; commit restores source order.
    entries: Vec<PreparedSelectedTracePortBatchEntry>,
}

pub(crate) enum PreparedSelectedTracePortBatchEntry {
    Skipped(DreamPort, Vec<u8>),
    InetUnconnected(DreamPort, u64, Vec<u8>),
    Ip(
        DreamPort,
        u64,
        crate::ip_tracer::PreparedEncodedIpTrace,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
    Ram(
        DreamPort,
        u64,
        Vec<u8>,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
    Os(DreamPort, u64, crate::port::PreparedSelectedTraceOsWrite),
    File(
        DreamPort,
        u64,
        Vec<u8>,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
}

impl PreparedSelectedTracePortBatchEntry {
    fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Os(_, _, write) => write.retire(),
            Self::Ip(_, _, frame, activity) => {
                drop(frame);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            }
            Self::Ram(_, _, payload, activity) | Self::File(_, _, payload, activity) => {
                drop(payload);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(activity)))
            }
            Self::Skipped(_, payload) | Self::InetUnconnected(_, _, payload) => {
                drop(payload);
                Ok(())
            }
        }
    }

    fn into_source(self) -> (DreamPort, Vec<u8>) {
        match self {
            Self::Skipped(port, payload) | Self::InetUnconnected(port, _, payload) => {
                (port, payload)
            }
            Self::Ram(port, _, payload, _) | Self::File(port, _, payload, _) => (port, payload),
            Self::Ip(port, _, frame, _) => (port, frame.into_payload()),
            Self::Os(port, _, write) => (port, write.into_payload()),
        }
    }
}

/// Refusal before any destination has seen a selected trace Port event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum SelectedTracePortBatchError {
    Identity(PortIdentityError),
    InvalidPayload,
    Storage,
}

/// Actual trace driver publication and independently retained observer incidents.
/// The caller retires the original refused OS write and incidents after its loan.
#[doc(hidden)]
pub struct SelectedTracePortCommitOutcome {
    pub delivered: bool,
    pub incidents: [Option<Box<dyn core::any::Any + Send>>; 2],
    pub(crate) refused: Option<(crate::port::SelectedPortWriteTurn, Vec<u8>)>,
    pub(crate) activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
    pub(crate) uncommitted: Option<PreparedSelectedTracePortBatchEntry>,
}

impl SelectedTracePortCommitOutcome {
    fn complete(delivered: bool, incident: Option<Box<dyn core::any::Any + Send>>) -> Self {
        Self {
            delivered,
            incidents: [incident, None],
            refused: None,
            activity: None,
            uncommitted: None,
        }
    }

    fn uncommitted(entry: PreparedSelectedTracePortBatchEntry) -> Self {
        let mut outcome = Self::complete(false, None);
        outcome.uncommitted = Some(entry);
        outcome
    }

    /// Retire the exact refused driver source and both incidents independently.
    /// Returns the first original incident after every source has retired.
    ///
    /// # Errors
    /// Returns the first observer, queue wake, or source retirement incident.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let mut first = self.incidents[0]
            .take()
            .or_else(|| self.incidents[1].take());
        let refused = self.refused.take().and_then(|(turn, payload)| {
            let first = turn.retire().err();
            drop(payload);
            first
        });
        let uncommitted = self
            .uncommitted
            .take()
            .and_then(|entry| entry.retire().err());
        let activity =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.activity.take())))
                .err();
        for incident in [self.incidents[1].take(), refused, activity, uncommitted]
            .into_iter()
            .flatten()
        {
            if first.is_none() {
                first = Some(incident);
            } else {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl PreparedSelectedTracePortBatch {
    /// Withdraw the original next route after the built-in tracer discards it.
    /// Its unused credit and payload must retire outside the table loan.
    ///
    /// # Panics
    /// Panics when no original route remains.
    pub fn discard_next_trace(&mut self) -> SelectedTracePortCommitOutcome {
        SelectedTracePortCommitOutcome::uncommitted(
            self.entries
                .pop()
                .expect("one original trace route remains"),
        )
    }

    /// Complete the original frame's clock using capacity admitted before the effect.
    /// A packet-limit refusal returns that same unused route for offloan retirement.
    ///
    /// # Errors
    /// Returns the original route when its actual generated timestamp exceeds its packet limit.
    ///
    /// # Panics
    /// Panics if no original route remains, or its clock capacity was not admitted.
    #[allow(
        clippy::result_large_err,
        reason = "clock refusal retains the original admitted driver token for offloan retirement"
    )]
    pub fn complete_next_trace_suffix(
        &mut self,
        original_len: usize,
        suffix: &[u8],
    ) -> Result<(), SelectedTracePortCommitOutcome> {
        let entry = self
            .entries
            .last_mut()
            .expect("one original trace route remains");
        let completed = match entry {
            PreparedSelectedTracePortBatchEntry::Os(_, _, write) => {
                write.complete_trace_suffix(original_len, suffix)
            }
            PreparedSelectedTracePortBatchEntry::Ip(_, _, frame, _) => {
                frame.complete_trace_suffix(original_len, suffix)
            }
            PreparedSelectedTracePortBatchEntry::Ram(_, _, payload, _)
            | PreparedSelectedTracePortBatchEntry::File(_, _, payload, _)
            | PreparedSelectedTracePortBatchEntry::Skipped(_, payload)
            | PreparedSelectedTracePortBatchEntry::InetUnconnected(_, _, payload) => {
                let prefix = payload.len() - original_len;
                assert!(
                    prefix + suffix.len() <= payload.capacity(),
                    "clock capacity precedes the effect"
                );
                payload.truncate(prefix);
                payload.extend_from_slice(suffix);
                true
            }
        };
        if completed {
            Ok(())
        } else {
            Err(SelectedTracePortCommitOutcome::uncommitted(
                self.entries.pop().expect("original route"),
            ))
        }
    }

    /// Whether every original frame has consumed its admitted queue seat.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Independently retire each unused original frame after its table loan.
    ///
    /// # Errors
    /// Returns the first original source-retirement incident.
    pub fn retire(mut self) -> std::thread::Result<()> {
        let mut first = None;
        for entry in self.entries.drain(..) {
            if let Err(incident) = entry.retire() {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Commit one route in the frozen session order. `false` means its local
    /// Port closed, belongs to another VM, or the IP driver dropped the frame.
    pub fn commit_next(&mut self, table: &mut PortTable) -> Option<bool> {
        self.commit_next_in(&mut SelectedTracePortCommit { table })
    }

    /// Publish one admitted route through the command's restricted capability.
    ///
    /// # Panics
    ///
    /// Panics if an unconnected inet route now requires a prepared connected
    /// driver effect, violating the retained admission invariant.
    pub fn commit_next_in(&mut self, authority: &mut SelectedTracePortCommit<'_>) -> Option<bool> {
        let outcome = self.commit_next_contained_in(authority)?;
        let delivered = outcome.delivered;
        if let Err(incident) = outcome.retire() {
            std::panic::resume_unwind(incident);
        }
        Some(delivered)
    }

    /// Commit one route while retaining actual publication and observer incidents.
    pub fn commit_next_contained(
        &mut self,
        table: &mut PortTable,
    ) -> Option<SelectedTracePortCommitOutcome> {
        self.commit_next_contained_in(&mut SelectedTracePortCommit { table })
    }

    /// Commit through the original restricted driver capability without replay.
    ///
    /// # Panics
    /// Panics if an admitted unconnected inet route now requires a connected
    /// driver effect, violating the retained admission invariant.
    pub fn commit_next_contained_in(
        &mut self,
        authority: &mut SelectedTracePortCommit<'_>,
    ) -> Option<SelectedTracePortCommitOutcome> {
        let table = &mut *authority.table;
        let entry = self.entries.pop()?;
        let port = match &entry {
            PreparedSelectedTracePortBatchEntry::Skipped(port, _)
            | PreparedSelectedTracePortBatchEntry::InetUnconnected(port, _, _)
            | PreparedSelectedTracePortBatchEntry::Ip(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::Ram(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::File(port, _, _, _)
            | PreparedSelectedTracePortBatchEntry::Os(port, _, _) => port,
        };
        if table.require_local_port(port).is_err() {
            return Some(SelectedTracePortCommitOutcome::uncommitted(entry));
        }
        match entry {
            entry @ PreparedSelectedTracePortBatchEntry::Skipped(_, _) => {
                Some(SelectedTracePortCommitOutcome::uncommitted(entry))
            }
            entry @ PreparedSelectedTracePortBatchEntry::InetUnconnected(_, id, _) => {
                if let Some((driver, ..)) = table.inet_drivers.get(&id) {
                    assert!(
                        driver.selected_profile_output_is_unconnected(),
                        "connected inet profile output needs a prepared driver effect"
                    );
                }
                Some(SelectedTracePortCommitOutcome::uncommitted(entry))
            }
            PreparedSelectedTracePortBatchEntry::Ip(port, id, frame, activity) => {
                let Some((tracer, _, _, _)) = table.ip_tracers.get_mut(&id) else {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Ip(port, id, frame, activity),
                    ));
                };
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                let mut outcome =
                    SelectedTracePortCommitOutcome::complete(frame.commit(tracer), incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::Ram(port, id, payload, activity) => {
                if !table.ram_files.contains_key(&id) {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Ram(port, id, payload, activity),
                    ));
                }
                // ETF starts with 131, which has no ram_file_drv command arm.
                // OTP accepts this output signal but sends no reply.
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                table.io_accounting.record_output(payload.len());
                let mut outcome = SelectedTracePortCommitOutcome::complete(true, incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::File(port, id, payload, activity) => {
                let Some(file) = table.ports.get_mut(&id).filter(|p| p.file_tracer_is_live())
                else {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::File(port, id, payload, activity),
                    ));
                };
                let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _ = activity.activate();
                }))
                .err();
                file.write_file_trace(&payload);
                let mut outcome = SelectedTracePortCommitOutcome::complete(true, incident);
                outcome.activity = Some(activity);
                Some(outcome)
            }
            PreparedSelectedTracePortBatchEntry::Os(port, id, write) => {
                if table.ports.get(&id).is_none_or(|port| port.closed) {
                    return Some(SelectedTracePortCommitOutcome::uncommitted(
                        PreparedSelectedTracePortBatchEntry::Os(port, id, write),
                    ));
                }
                Some(write.commit_contained())
            }
        }
    }

    /// Publish every route in frozen order without another allocation point.
    pub fn commit(mut self, table: &mut PortTable) {
        while self.commit_next(table).is_some() {}
    }
}

enum PreparedSelectedIpTraceBatchEntry {
    Skipped(DreamPort, Vec<u8>),
    Ready(
        DreamPort,
        u64,
        crate::ip_tracer::PreparedEncodedIpTrace,
        Arc<crate::profile_activity::PortActivityToken>,
    ),
}

impl PreparedSelectedIpTraceBatch {
    /// Commit the next port route in the frozen fanout order.
    pub fn commit_next(&mut self, table: &mut PortTable) -> Option<bool> {
        let (port, id, frame, activity) = match self.entries.pop()? {
            PreparedSelectedIpTraceBatchEntry::Skipped(_port, _payload) => return Some(false),
            PreparedSelectedIpTraceBatchEntry::Ready(port, id, frame, activity) => {
                (port, id, frame, activity)
            }
        };
        if table.require_local_port(&port).is_err() {
            return Some(false);
        }
        let Some((tracer, _, _, _)) = table.ip_tracers.get_mut(&id) else {
            return Some(false);
        };
        let _ = activity.activate();
        Some(frame.commit(tracer))
    }

    /// Publish each frozen frame or drop notice in source order without growth.
    pub fn commit(mut self, table: &mut PortTable) {
        while self.commit_next(table).is_some() {}
    }
}

// Keep the unpublished host object inline: open preparation returns typed
// host failures, and boxing would add an allocation after host construction
// before the pre-reserved, allocation-free table publication.
#[allow(clippy::large_enum_variant)]
enum PreparedPortOpenSlot {
    Os(Port),
    Ram(RamFilePort),
    Inet(InetDriverPort),
    Tracer { tracer: IpTracerPort, name: String },
}

/// An original Live-row link reservation held through trace admission.
#[doc(hidden)]
#[must_use = "a prepared link must commit or release its reservation"]
pub struct PreparedPortLink<'table> {
    table: &'table mut PortTable,
    link: crate::port_id::PreparedSelectedPortLink,
}
impl PreparedPortLink<'_> {
    /// Borrow the original Home table for trace admission.
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        self.table
    }
    /// Install the reserved endpoint after all fallible preparation.
    pub fn commit(self) -> bool {
        self.link.commit()
    }
}

/// Allocation-complete selected owner-link removal.
#[doc(hidden)]
#[must_use = "a prepared port unlink must commit or release its table borrow"]
pub struct PreparedPortUnlink<'table> {
    table: &'table mut PortTable,
    port_id: u64,
    remove: bool,
    caller: DreamPid,
    profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

// Capacity for one original port delivery obligation across its target wait.
// This is storage credit in the existing delivery FIFO, not live membership.
struct PendingPortDeliveryCredit {
    reserved: Arc<AtomicUsize>,
    armed: bool,
}

impl PendingPortDeliveryCredit {
    fn consume(mut self, table: &PortTable) {
        assert!(
            Arc::ptr_eq(&self.reserved, &table.pending_port_delivery_credits),
            "original delivery credit belongs to this exact table queue"
        );
        self.armed = false;
        let previous = self.reserved.fetch_sub(1, Ordering::AcqRel);
        assert!(
            previous > 0,
            "one delivery consumes one admitted queue credit"
        );
    }
}

impl Drop for PendingPortDeliveryCredit {
    fn drop(&mut self) {
        if self.armed {
            let previous = self.reserved.fetch_sub(1, Ordering::AcqRel);
            assert!(
                previous > 0,
                "one canceled delivery releases one queue credit"
            );
        }
    }
}

/// Allocation-complete selected port-owner replacement.
#[doc(hidden)]
#[must_use = "a prepared port connect must commit or release its reservation"]
pub struct PreparedPortConnect {
    port_id: u64,
    port: DreamPort,
    old_owner: DreamPid,
    new_owner: DreamPid,
    deliver_connected: bool,
    delivery_credit: Option<PendingPortDeliveryCredit>,
    link: Option<crate::port_id::PreparedSelectedPortLink>,
    target_source: Option<dreamvm_bif_inet::PreparedClassicTargetConnect>,
    target_profiled: Option<bool>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

/// Original preadmitted Connected delivery retained until its SEND trace settles.
#[doc(hidden)]
#[must_use = "the original acknowledgement must publish or retire its queue credit"]
pub struct PreparedPortConnectedDelivery {
    port: DreamPort,
    owner: DreamPid,
    credit: PendingPortDeliveryCredit,
}

impl PreparedPortConnectedDelivery {
    /// Publish the exact acknowledgement without allocation.
    ///
    /// # Panics
    /// Panics if called against another table or without its original queue seat.
    pub fn commit(self, table: &mut PortTable) {
        let Self {
            port,
            owner,
            credit,
        } = self;
        credit.consume(table);
        assert!(table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity());
        table
            .pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                port,
                owner,
                binary_mode: false,
                owner_linked: false,
                message: PortMessage::Connected,
            }));
    }

    /// Retire the unchanged acknowledgement and credit after restoring loans.
    ///
    /// # Errors
    /// Returns the original retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// One live port-info driver callback retained until its result installs.
#[doc(hidden)]
#[must_use = "a prepared port-info callback must commit or release its reservation"]
pub struct PreparedPortInfoActivity {
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedPortInfoActivity {
    /// Record this original callback while retaining its token for separate retirement.
    #[doc(hidden)]
    pub fn activate(&self) -> bool {
        self.profile_activity.activate()
    }

    /// Record the immediate callback after the destination installs.
    pub fn commit(self) -> bool {
        self.profile_activity.activate()
    }
}

struct PreparedPrimitivePortConnectEffect {
    source: dreamvm_bif_inet::PreparedClassicTargetConnect,
    link: crate::port_id::PreparedSelectedPortLink,
    target: DreamPid,
    add_link: bool,
    expected_owner: Option<DreamPid>,
    activity: Arc<crate::profile_activity::PortActivityToken>,
}
impl dreamvm_resources::inet_control::SelectedPrimitivePortConnectEffect
    for PreparedPrimitivePortConnectEffect
{
    fn serve(
        &mut self,
        target: &DreamPid,
        deliveries: &Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        if target != &self.target {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        }
        let link = &mut self.link;
        let mut linked = false;
        if !self.source.commit_with_graph(
            deliveries,
            target,
            self.expected_owner.as_ref(),
            |update| link.commit_target_owner(self.add_link, &mut linked, update),
        ) {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        }
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.activity.activate()));
        let (profiled, incident) = match activation {
            Ok(profiled) => (profiled, None),
            Err(incident) => (self.activity.captured_activation(), Some(incident)),
        };
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
            accepted: true,
            linked,
            profiled,
            incident,
        }
    }
}

/// Original accepted connect receipt and its unexecuted observer source.
#[doc(hidden)]
pub struct SelectedPortConnectCommit {
    linked: bool,
    target_profiled: Option<bool>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}
impl SelectedPortConnectCommit {
    /// Complete the original observer outside registry and graph guards.
    #[doc(hidden)]
    pub fn finish_callbacks(
        self,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        let Self {
            linked,
            target_profiled,
            profile_activity,
        } = self;
        let mut incident = None;
        let profiled = match target_profiled {
            Some(profiled) => profiled,
            None => match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                profile_activity.activate()
            })) {
                Ok(profiled) => profiled,
                Err(first) => {
                    incident = Some(first);
                    profile_activity.captured_activation()
                }
            },
        };
        if let Err(later) =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(profile_activity)))
        {
            if incident.is_none() {
                incident = Some(later);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(later)))
            {
                std::mem::forget(secondary);
            }
        }
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
            accepted: true,
            linked,
            profiled,
            incident,
        }
    }
}

impl PreparedPortConnect {
    /// Original target identity retained by this connect.
    #[doc(hidden)]
    #[must_use]
    pub fn target(&self) -> &DreamPid {
        &self.new_owner
    }

    /// Original canonical port retained by this connect.
    #[doc(hidden)]
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Move only the original weak permission and graph credit into the target
    /// signal. The origin retains this same result/acknowledgement token.
    /// # Errors
    /// Returns the original completion producer before source withdrawal if
    /// the exact one-element effect carrier cannot be admitted.
    /// # Panics
    /// Panics if this token has already lent its original target effect.
    #[doc(hidden)]
    pub fn prepare_target_grant(
        &mut self,
        ack: dreamvm_resources::inet_control::SelectedPrimitivePortConnectAck,
    ) -> Result<
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant,
        dreamvm_resources::inet_control::SelectedPrimitivePortConnectAck,
    > {
        let mut seat = Vec::new();
        if seat.try_reserve_exact(1).is_err() || seat.capacity() != 1 {
            return Err(ack);
        }
        let source = self
            .target_source
            .take()
            .expect("one primitive grant borrows its original weak source");
        let link = self
            .link
            .take()
            .expect("one primitive grant borrows its original graph credit");
        seat.push(PreparedPrimitivePortConnectEffect {
            source,
            link,
            target: self.new_owner.clone(),
            add_link: !self.deliver_connected,
            expected_owner: self.deliver_connected.then(|| self.old_owner.clone()),
            activity: Arc::clone(&self.profile_activity),
        });
        let effect: Box<[PreparedPrimitivePortConnectEffect; 1]> = seat
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted primitive effect seat"));
        Ok(dreamvm_resources::inet_control::SelectedPrimitivePortConnectGrant::new(effect, ack))
    }

    /// Retain the actual target callback profile result for origin publication.
    #[doc(hidden)]
    pub fn finish_target_outcome(
        &mut self,
        outcome: &dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome,
    ) {
        if outcome.accepted {
            self.target_profiled = Some(outcome.profiled);
        }
    }

    /// Publish only the original bang acknowledgement after target acceptance.
    /// The source token stays in its task until postlease retirement.
    ///
    /// # Panics
    /// Panics if the original target has not accepted this effect.
    #[doc(hidden)]
    pub fn finish_target_publication(&mut self, table: &mut PortTable) -> bool {
        let profiled = self
            .target_profiled
            .expect("original target accepted before caller publication");
        if self.deliver_connected {
            self.delivery_credit
                .take()
                .expect("original bang retains its queue credit")
                .consume(table);
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port: self.port.clone(),
                    owner: self.old_owner.clone(),
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Connected,
                }));
            self.deliver_connected = false;
        }
        profiled
    }

    /// Move the original Connected acknowledgement after its owner effect.
    ///
    /// # Panics
    /// Panics if the original target has not accepted or its credit was consumed.
    #[doc(hidden)]
    pub fn take_connected_delivery(&mut self) -> Option<PreparedPortConnectedDelivery> {
        assert!(
            self.target_profiled.is_some(),
            "accepted owner effect precedes ACK handoff"
        );
        if !std::mem::take(&mut self.deliver_connected) {
            return None;
        }
        Some(PreparedPortConnectedDelivery {
            port: self.port.clone(),
            owner: self.old_owner.clone(),
            credit: self
                .delivery_credit
                .take()
                .expect("original Connected queue credit"),
        })
    }

    /// Commit the original bang on its port home without a target link.
    /// The original token and acknowledgement credit remain retained until
    /// publication and postlease retirement.
    ///
    /// # Panics
    /// Panics if called for a BIF connect, against another table, or after its
    /// original graph or acknowledgement credit was consumed.
    #[doc(hidden)]
    pub fn commit_bang_at_home(
        &mut self,
        table: &mut PortTable,
    ) -> dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome {
        let Some(committed) = self.commit_bang_canonical(table) else {
            return dreamvm_resources::inet_control::SelectedPrimitivePortConnectOutcome::default();
        };
        let outcome = committed.finish_callbacks();
        self.finish_target_outcome(&outcome);
        outcome
    }

    /// Commit only the original bang owner graph under the trace/Live fence.
    /// The existing receipt retains the same profile callback for offguard finish.
    ///
    /// # Panics
    /// Panics if this is not the original bang or its queue/graph credit was consumed.
    #[doc(hidden)]
    pub fn commit_bang_canonical(
        &mut self,
        table: &mut PortTable,
    ) -> Option<SelectedPortConnectCommit> {
        assert!(
            self.deliver_connected,
            "bang retains its original acknowledgement"
        );
        let credit = self
            .delivery_credit
            .as_ref()
            .expect("original bang acknowledgement credit");
        assert!(
            Arc::ptr_eq(&credit.reserved, &table.pending_port_delivery_credits),
            "original bang executes on its exact table queue",
        );
        let link = self.link.as_mut().expect("original bang graph credit");
        let accepted = if let Some(ClassicPortSeat::Live { resource, .. }) =
            table.classic_ports.get(&self.port_id)
        {
            resource.connect_bang_with_graph(&self.new_owner, &self.old_owner, |update| {
                link.commit_target_owner(false, &mut false, update)
            })
        } else {
            // Non-classic drivers retain their connected PID in this exact
            // Home table. Bang connect changes that owner without adding a link.
            link.commit_target_owner(false, &mut false, &mut || {
                if table.owner_snapshot(&self.port).ok().flatten().as_ref() != Some(&self.old_owner)
                {
                    return false;
                }
                if let Some(port) = table.ports.get_mut(&self.port_id) {
                    port.connect(self.new_owner.clone());
                } else if let Some((_, _, owner)) = table.ram_files.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else if let Some((_, _, owner, ..)) = table.inet_drivers.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else if let Some((_, _, owner, _)) = table.ip_tracers.get_mut(&self.port_id) {
                    *owner = self.new_owner.clone();
                } else {
                    return false;
                }
                true
            })
        };
        if !accepted {
            return None;
        }
        Some(SelectedPortConnectCommit {
            linked: false,
            target_profiled: None,
            profile_activity: Arc::clone(&self.profile_activity),
        })
    }

    /// Whether this original connect must be served at its proposed target.
    #[doc(hidden)]
    #[must_use]
    pub fn requires_target_service(&self) -> bool {
        self.target_source.is_some() && !self.deliver_connected
    }

    /// Replace the exact validated owner after the caller's terminal installs.
    /// Returns whether this callback captured a runnable-port profile edge.
    /// # Errors
    /// Returns the original dormant token if the classic provider closed or
    /// its exact delivery registration disappeared before owner publication.
    ///
    /// # Panics
    /// Panics if a prepared bang loses its original queue credit or commits
    /// against another table. Profile observers may also panic during activation.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the original prepared token without another allocation"
    )]
    pub fn commit(self, table: &mut PortTable) -> Result<bool, Self> {
        let outcome = self.commit_canonical(table)?.finish_callbacks();
        if let Some(incident) = outcome.incident {
            std::panic::resume_unwind(incident);
        }
        Ok(outcome.profiled)
    }

    /// Commit only the original owner/link graph and acknowledgement.
    /// Original observer ownership remains in the returned receipt.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original prepared connect"
    )]
    pub fn commit_canonical(
        self,
        table: &mut PortTable,
    ) -> Result<SelectedPortConnectCommit, Self> {
        if self.target_profiled.is_none()
            && let Some(ClassicPortSeat::Live { resource, .. }) =
                table.classic_ports.get(&self.port_id)
            && !resource.connect_owner(&self.new_owner)
        {
            return Err(self);
        }
        let Self {
            port_id,
            port,
            old_owner,
            new_owner,
            deliver_connected,
            delivery_credit,
            link,
            target_source: _,
            target_profiled,
            profile_activity,
        } = self;

        if target_profiled.is_some() {
            // Original target already committed owner and graph.
        } else if let Some(port) = table.ports.get_mut(&port_id) {
            port.connect(new_owner);
        } else if let Some((_, _, owner)) = table.ram_files.get_mut(&port_id) {
            *owner = new_owner;
        } else if let Some((_, _, owner, ..)) = table.inet_drivers.get_mut(&port_id) {
            *owner = new_owner;
        } else if let Some((_, _, owner, _)) = table.ip_tracers.get_mut(&port_id) {
            *owner = new_owner;
        } else if matches!(
            table.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Live { .. })
        ) {
            // The same canonical resource owner committed above.
        } else {
            unreachable!("a prepared port connect retains one live table slot");
        }
        let linked = if let Some(link) = link
            && target_profiled.is_none()
            && !deliver_connected
        {
            link.commit()
        } else {
            false
        };
        if deliver_connected {
            delivery_credit
                .expect("original bang retains its queue credit")
                .consume(table);
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port,
                    owner: old_owner,
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Connected,
                }));
        }
        Ok(SelectedPortConnectCommit {
            linked,
            target_profiled,
            profile_activity,
        })
    }
}

/// Borrowing selected OS-port command with a dormant host worker.
#[doc(hidden)]
#[must_use = "a prepared port command must install its trap or retire"]
pub struct PreparedPortCommand<'table> {
    table: &'table mut PortTable,
    port: DreamPort,
    attributed: Option<DreamPid>,
    suspended: bool,
    write: crate::port::PreparedSelectedPortWrite,
}

/// Original dormant OS command after its table borrow is released.
#[doc(hidden)]
#[must_use = "the original command must commit once or retire after loans"]
pub struct PreparedOwnedPortCommand {
    port: DreamPort,
    attributed: Option<DreamPid>,
    suspended: bool,
    write: PreparedOwnedPortWrite,
}

impl PreparedOwnedPortCommand {
    /// Borrow the original full Port identity retained by this command.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Withdraw the original completion before releasing its dormant worker.
    ///
    /// # Panics
    /// Panics if the original completion was already withdrawn.
    pub fn take_trap(&mut self) -> Option<dreamvm_error::TrapFuture> {
        match &mut self.write {
            PreparedOwnedPortWrite::Awaited(write) => Some(write.take_trap()),
            PreparedOwnedPortWrite::Accepted(_) => None,
        }
    }

    /// Preserve the single original busy snapshot.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Release the original admitted worker against its unchanged Home table.
    pub fn commit(self, table: &mut PortTable) -> (bool, SelectedPortRetirement) {
        let Self {
            port,
            attributed,
            suspended,
            write,
        } = self;
        if suspended && let Some(pid) = attributed {
            table.record_busy_suspend(pid, port);
        }
        match write {
            PreparedOwnedPortWrite::Awaited(write) => (true, write.commit()),
            PreparedOwnedPortWrite::Accepted(write) => {
                let outcome = write.commit_contained();
                let delivered = outcome.delivered;
                (delivered, SelectedPortRetirement::accepted_command(outcome))
            }
        }
    }

    /// Retire the dormant original command outside table and resident loans.
    ///
    /// # Errors
    /// Returns the original contained source-retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            port: _,
            attributed: _,
            suspended: _,
            write,
        } = self;
        match write {
            PreparedOwnedPortWrite::Awaited(write) => write.retire(),
            PreparedOwnedPortWrite::Accepted(write) => write.retire(),
        }
    }
}

enum PreparedOwnedPortWrite {
    Awaited(crate::port::PreparedSelectedPortWrite),
    Accepted(crate::port::PreparedSelectedTraceOsWrite),
}

/// Actual installed flat output callback, retained on its original Home request.
#[doc(hidden)]
#[must_use = "the admitted flat callback must execute or retire"]
pub enum SelectedFlatPortCommandDriver {
    /// One operation-admitted cold source seat, never an inline dormant worker.
    Os(Vec<PreparedOwnedPortCommand>),
    /// Original RAM driver input; decode follows RECEIVE.
    Ram,
    /// Original IP or file tracer input; framing follows RECEIVE.
    Tracer,
}

impl SelectedFlatPortCommandDriver {
    /// Retire an unexecuted callback outside all runtime loans.
    ///
    /// # Errors
    /// Returns the original OS preparation's contained retirement incident.
    pub fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::Os(mut commands) => {
                let mut incident = None;
                for command in commands.drain(..) {
                    PortTable::retain_first_incident(&mut incident, command.retire());
                }
                incident.map_or(Ok(()), Err)
            }
            Self::Ram | Self::Tracer => Ok(()),
        }
    }
}

/// Borrowing selected RAM-file command with every reply allocation complete.
#[doc(hidden)]
#[must_use = "a prepared RAM-file port command must commit or release its table borrow"]
pub struct PreparedPortRamCommand<'table, 'command> {
    table: &'table mut PortTable,
    port_id: u64,
    command: Option<crate::ram_file::PreparedRamFileCommand<'command>>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    io_accounting: Arc<IoAccounting>,
    pending_messages: Arc<AtomicUsize>,
    payload_len: usize,
}

enum PreparedTracerFrame {
    Ip(crate::ip_tracer::PreparedEncodedIpTrace),
    File(Vec<u8>),
}

/// Allocation-complete immediate IP or file tracer output callback.
#[doc(hidden)]
#[must_use = "install the command return before committing the tracer callback"]
pub struct PreparedPortTracerCommand {
    port_id: u64,
    frame: PreparedTracerFrame,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    payload_len: usize,
}

impl PreparedPortTracerCommand {
    /// Return the exact unexecuted frame and observer outside its caller's loans.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            frame,
            profile_activity,
            port_id: _,
            payload_len: _,
        } = self;
        SelectedPortRetirement::callback_sources(Some(frame), profile_activity, None, None)
    }

    /// Run observer and actual output independently; return all retired sources.
    ///
    /// The caller retires the returned owner after its table and heap loans end.
    #[doc(hidden)]
    pub fn commit(self, table: &mut PortTable) -> (bool, SelectedPortRetirement) {
        let Self {
            port_id,
            frame,
            profile_activity,
            payload_len,
        } = self;
        if !table.ip_tracers.contains_key(&port_id)
            && !table
                .ports
                .get(&port_id)
                .is_some_and(|p| p.file_tracer_is_live())
        {
            return (
                false,
                SelectedPortRetirement::callback_sources(Some(frame), profile_activity, None, None),
            );
        }
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| profile_activity.activate()));
        let (captured, incident) = match activation {
            Ok(captured) => (captured, None),
            Err(incident) => (profile_activity.captured_activation(), Some(incident)),
        };
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match frame {
            PreparedTracerFrame::Ip(frame) => {
                let (tracer, _, _, _) = table
                    .ip_tracers
                    .get_mut(&port_id)
                    .expect("the original prepared IP row remains installed");
                let _ = frame.commit(tracer);
                table.io_accounting.record_output(payload_len);
            }
            PreparedTracerFrame::File(payload) => {
                table
                    .ports
                    .get_mut(&port_id)
                    .expect("original file driver")
                    .write_file_trace(&payload);
            }
        }))
        .err();
        (
            captured,
            SelectedPortRetirement::callback_sources(None, profile_activity, incident, callback),
        )
    }
}

/// Read-only linked tracer control with callback activity already reserved.
///
/// The table borrow keeps the live driver in place until reply installation.
/// IP `$p` returns a binary; file `$f` returns a byte list.
#[doc(hidden)]
#[must_use = "install the reply before committing its driver callback"]
pub struct PreparedTracerPortControl<'table> {
    _table_borrow: std::marker::PhantomData<&'table PortTable>,
    reply: [u8; 3],
    reply_len: usize,
    binary_reply: bool,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedTracerPortControl<'_> {
    /// Withdraw the original callback activity for guard-free observation.
    #[doc(hidden)]
    pub fn into_profile_activity(self) -> Arc<crate::profile_activity::PortActivityToken> {
        self.profile_activity
    }

    /// OTP's IP `$p` bytes `<<0, ListenPort:16>>`, or file `$f` byte `[0]`.
    #[must_use]
    pub fn reply_bytes(&self) -> &[u8] {
        &self.reply[..self.reply_len]
    }

    /// Whether the original driver sets PORT_CONTROL_FLAG_BINARY.
    #[must_use]
    pub fn binary_reply(&self) -> bool {
        self.binary_reply
    }

    /// Record the immediate driver callback after reply installation.
    pub fn commit(self) -> bool {
        self.profile_activity.activate()
    }
}

/// Source-free reply and optional unpublished effect for an inet control.
///
/// The scheduler must build and arm the reply before calling `commit`. A
/// dropped transaction closes any candidate socket and leaves the linked
/// driver unopened, so a refused destination build can retry this call.
#[doc(hidden)]
#[must_use = "install the reply before committing its driver effect"]
pub struct PreparedInetPortControl<'table> {
    reply: Vec<u8>,
    effect: PreparedInetPortControlEffect<'table>,
    profile_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

enum PreparedInetPortControlEffect<'table> {
    None,
    Open(PreparedInetDriverOpen<'table>),
    Setopts {
        options: PreparedInetDriverSetopts<'table>,
        notices: Vec<dreamvm_resources::socket_delivery::PreparedSocketNotice>,
    },
}

impl PreparedInetPortControl<'_> {
    /// Withdraw the admitted reply bytes without committing the driver effect.
    ///
    /// Leaves this guard's reply empty while retaining its effect and callback
    /// activity. Install the reply before committing the original guard; dropping
    /// the guard still abandons its unpublished effect.
    #[doc(hidden)]
    pub fn take_reply(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.reply)
    }

    /// Retain the original activity outside the borrowing driver commit.
    #[doc(hidden)]
    pub fn take_profile_activity(
        &mut self,
    ) -> Option<Arc<crate::profile_activity::PortActivityToken>> {
        self.profile_activity.take()
    }

    /// Exact `port_control/3` reply bytes, including the OTP status byte.
    #[must_use]
    pub fn reply_bytes(&self) -> &[u8] {
        &self.reply
    }

    /// Publish the previously prepared socket after destination installation.
    /// Returns whether this callback captured a runnable-port profile edge.
    pub fn commit(self) -> bool {
        let captured = self
            .profile_activity
            .as_ref()
            .is_some_and(|activity| activity.activate());
        match self.effect {
            PreparedInetPortControlEffect::None => {}
            PreparedInetPortControlEffect::Open(open) => open.commit(),
            PreparedInetPortControlEffect::Setopts { options, notices } => {
                options.commit();
                for notice in notices {
                    notice.commit();
                }
            }
        }
        captured
    }
}

/// Runnable-port activity reserved for an admitted one-shot inet callback.
///
/// BIND and LISTEN retain their reply separately because a host syscall runs
/// only after the scheduler installs a saved-result trap. Dropping this guard
/// before that admission records no event.
#[doc(hidden)]
#[must_use = "commit the admitted inet callback or release its reservation"]
pub struct PreparedInetPortActivity {
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
}

impl PreparedInetPortActivity {
    /// Withdraw original admitted activity before an independent host callback.
    #[doc(hidden)]
    pub fn into_profile_activity(self) -> Arc<crate::profile_activity::PortActivityToken> {
        self.profile_activity
    }

    /// Start the admitted callback after its reply terminal is installed.
    pub fn start(self) -> ActiveInetPortActivity {
        let captured = self.profile_activity.activate();
        ActiveInetPortActivity {
            profile_activity: self.profile_activity,
            captured,
        }
    }
}

/// An inet callback whose active edge has been published.
#[doc(hidden)]
#[must_use = "finish the callback after its host effect or private reply"]
pub struct ActiveInetPortActivity {
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    captured: bool,
}

impl ActiveInetPortActivity {
    /// Publish the matching inactive edge and report whether activity was
    /// captured for scheduler backpressure.
    pub fn finish(self) -> bool {
        let captured = self.captured;
        drop(self.profile_activity);
        captured
    }
}

fn selected_inet_control_reply(
    error: Option<InetDriverOpenError>,
) -> Result<Vec<u8>, crate::ResidentPortControlError> {
    let name = match &error {
        None => None,
        Some(InetDriverOpenError::BadSequence) => Some("exbadseq"),
        Some(InetDriverOpenError::Invalid) => Some("einval"),
        Some(InetDriverOpenError::UnsupportedFamily) => Some("eafnosupport"),
        Some(InetDriverOpenError::UnsupportedProtocol) => Some("eprotonosupport"),
        Some(InetDriverOpenError::Host(error)) => {
            error.raw_os_error().and_then(crate::errno::errno_name)
        }
        Some(InetDriverOpenError::ResourceLimit) => {
            return Err(crate::ResidentPortControlError::SystemLimit);
        }
    };
    let fallback = match &error {
        Some(InetDriverOpenError::Host(error)) if name.is_none() => error.raw_os_error(),
        _ => None,
    };
    let mut digits = [0u8; 11];
    let mut digit_start = digits.len();
    if let Some(code) = fallback {
        let mut magnitude = code.unsigned_abs();
        loop {
            digit_start -= 1;
            digits[digit_start] = b'0' + (magnitude % 10) as u8;
            magnitude /= 10;
            if magnitude == 0 {
                break;
            }
        }
        if code < 0 {
            digit_start -= 1;
            digits[digit_start] = b'-';
        }
    }
    let suffix_len = if error.is_none() {
        0
    } else {
        name.map_or_else(
            || {
                if fallback.is_some() {
                    6 + digits.len() - digit_start
                } else {
                    3
                }
            },
            str::len,
        )
    };
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(1 + suffix_len)
        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
    reply.push(if error.is_some() { 0 } else { 1 });
    if let Some(name) = name {
        reply.extend_from_slice(name.as_bytes());
    } else if fallback.is_some() {
        reply.extend_from_slice(b"errno_");
        reply.extend_from_slice(&digits[digit_start..]);
    } else if error.is_some() {
        reply.extend_from_slice(b"eio");
    }
    Ok(reply)
}

/// Private bind reply retained without allocation after a one-shot host bind.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectedInetBindReply {
    bytes: [u8; 32],
    len: u8,
}

impl SelectedInetBindReply {
    /// Encode the exact OTP private reply without allocating after `bind(2)`.
    #[must_use]
    pub fn from_result(result: Result<u16, InetDriverBindError>) -> Self {
        let mut reply = Self {
            bytes: [0; 32],
            len: 1,
        };
        match result {
            Ok(port) => {
                reply.bytes[0] = 1;
                reply.append(&port.to_be_bytes());
            }
            Err(error) => {
                let name = match &error {
                    InetDriverBindError::BadPort => Some("exbadport"),
                    InetDriverBindError::Invalid => Some("einval"),
                    InetDriverBindError::UnsupportedFamily => Some("eafnosupport"),
                    InetDriverBindError::Host(error) => {
                        error.raw_os_error().and_then(crate::errno::errno_name)
                    }
                };
                if let Some(name) = name {
                    reply.append(name.as_bytes());
                } else if let InetDriverBindError::Host(error) = error {
                    if let Some(code) = error.raw_os_error() {
                        reply.append(b"errno_");
                        let mut digits = [0u8; 11];
                        let mut start = digits.len();
                        let mut magnitude = code.unsigned_abs();
                        loop {
                            start -= 1;
                            digits[start] = b'0' + (magnitude % 10) as u8;
                            magnitude /= 10;
                            if magnitude == 0 {
                                break;
                            }
                        }
                        if code < 0 {
                            start -= 1;
                            digits[start] = b'-';
                        }
                        reply.append(&digits[start..]);
                    } else {
                        reply.append(b"eio");
                    }
                }
            }
        }
        reply
    }

    fn append(&mut self, bytes: &[u8]) {
        let start = usize::from(self.len);
        let end = start + bytes.len();
        assert!(
            end <= self.bytes.len(),
            "OTP bind reply exceeds fixed capacity"
        );
        self.bytes[start..end].copy_from_slice(bytes);
        self.len = end as u8;
    }

    /// Return the complete private control reply, including its status byte.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

/// Build OTP's private bind reply after an admitted one-shot host bind.
///
/// This only encodes a typed result. It never calls `bind(2)` and must not
/// cause the scheduler to repeat that effect after a destination refusal.
#[doc(hidden)]
pub fn selected_inet_bind_reply(
    result: Result<u16, InetDriverBindError>,
) -> Result<Vec<u8>, crate::ResidentPortControlError> {
    let fixed = SelectedInetBindReply::from_result(result);
    let mut reply = Vec::new();
    reply
        .try_reserve_exact(fixed.as_bytes().len())
        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
    reply.extend_from_slice(fixed.as_bytes());
    Ok(reply)
}

/// Original admitted RAM callback after releasing its preparation table loan.
#[doc(hidden)]
#[must_use = "the original RAM callback must execute or retire"]
pub struct PreparedPortRamCallback<'command> {
    port: DreamPort,
    home: usize,
    command: Option<crate::ram_file::PreparedRamFileCommand<'command>>,
    profile_activity: Arc<crate::profile_activity::PortActivityToken>,
    io_accounting: Arc<IoAccounting>,
    pending_messages: Arc<AtomicUsize>,
    payload_len: usize,
}

impl PreparedPortRamCallback<'_> {
    /// Capture the original observer outside table and resident loans.
    ///
    /// # Errors
    /// Returns the original observer incident without consuming the callback.
    pub fn activate(&self) -> std::thread::Result<bool> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.profile_activity.activate()
        }))
    }

    /// Mutate the preadmitted file without invoking or dropping its observer.
    ///
    /// # Panics
    /// Panics if the original Home or qualified installed RAM seat changes.
    pub fn commit_body(self, table: &mut PortTable) -> SelectedPortRetirement {
        let Self {
            port,
            home,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        assert_eq!(
            table.original_home(),
            home,
            "original RAM callback keeps its Home"
        );
        let port_id = table
            .require_local_port(&port)
            .expect("original RAM callback keeps its VM");
        assert!(
            table.port_exists(port_id),
            "original RAM callback keeps its installed seat"
        );
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            io_accounting.record_output(payload_len);
            if let Some(command) = command {
                let (file, _, _) = table
                    .ram_files
                    .get_mut(&port_id)
                    .expect("original admitted RAM driver remains installed");
                command.commit(file);
                pending_messages.fetch_add(1, Ordering::Relaxed);
            }
        }))
        .err();
        SelectedPortRetirement::callback_sources(None, profile_activity, None, callback)
    }
}

impl<'command> PreparedPortRamCommand<'_, 'command> {
    /// Release the table loan while retaining the exact admitted callback.
    ///
    /// # Panics
    /// Panics if the supplied Port is not this original prepared table seat.
    pub fn into_callback(self, port: &DreamPort) -> PreparedPortRamCallback<'command> {
        let Self {
            table,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        assert_eq!(
            table.require_local_port(port),
            Ok(port_id),
            "original RAM seat identity"
        );
        PreparedPortRamCallback {
            port: port.clone(),
            home: table.original_home(),
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        }
    }

    /// Release unpublished byte-only RAM scratch and retain its observer source.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            table: _,
            port_id: _,
            command: _,
            profile_activity,
            io_accounting: _,
            pending_messages: _,
            payload_len: _,
        } = self;
        SelectedPortRetirement::callback_sources(None, profile_activity, None, None)
    }

    /// Lend only trace publication while preserving the prepared file state.
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self.table }
    }

    /// Run observer and actual mutation independently; return all retired sources.
    ///
    /// The caller retires the returned owner after its table and heap loans end.
    #[doc(hidden)]
    pub fn commit(self) -> (bool, SelectedPortRetirement) {
        let Self {
            table,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len,
        } = self;
        let activation =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| profile_activity.activate()));
        let (captured, incident) = match activation {
            Ok(captured) => (captured, None),
            Err(incident) => (profile_activity.captured_activation(), Some(incident)),
        };
        let callback = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            io_accounting.record_output(payload_len);
            if let Some(command) = command {
                let (file, _, _) = table
                    .ram_files
                    .get_mut(&port_id)
                    .expect("original prepared RAM driver remains installed");
                command.commit(file);
                pending_messages.fetch_add(1, Ordering::Relaxed);
            }
        }))
        .err();
        (
            captured,
            SelectedPortRetirement::callback_sources(None, profile_activity, incident, callback),
        )
    }
}

impl PreparedPortCommand<'_> {
    /// Release the table loan while retaining the original unexecuted command.
    pub fn into_retirement(self) -> SelectedPortRetirement {
        let Self {
            table: _,
            port: _,
            attributed: _,
            suspended: _,
            write,
        } = self;
        SelectedPortRetirement {
            driver_retirement: Some(SelectedPortDriverRetirement::DormantCommand(write)),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    /// Move the original dormant write and busy snapshot out of its table loan.
    pub fn into_owned(self) -> PreparedOwnedPortCommand {
        let Self {
            table: _,
            port,
            attributed,
            suspended,
            write,
        } = self;
        PreparedOwnedPortCommand {
            port,
            attributed,
            suspended,
            write: PreparedOwnedPortWrite::Awaited(write),
        }
    }

    /// Lend only trace publication before releasing the dormant worker.
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self.table }
    }

    /// Withdraw the exact destination-scoped completion before commit.
    pub fn take_trap(&mut self) -> dreamvm_error::TrapFuture {
        self.write.take_trap()
    }

    /// Withdraw the same dormant write trap mapped to a lexical send return.
    pub fn take_return_trap(
        &mut self,
        return_value: crate::SelectedPortWriteReturn,
    ) -> dreamvm_error::TrapFuture {
        self.write.take_return_trap(return_value)
    }

    /// Whether OTP's single busy snapshot requires a sender suspension row.
    #[must_use]
    pub fn suspended(&self) -> bool {
        self.suspended
    }

    /// Publish table accounting and release the already-admitted host worker.
    pub fn commit(self) -> SelectedPortRetirement {
        let Self {
            table,
            port,
            attributed,
            suspended,
            write,
        } = self;
        PreparedOwnedPortCommand {
            port,
            attributed,
            suspended,
            write: PreparedOwnedPortWrite::Awaited(write),
        }
        .commit(table)
        .1
    }
}

/// Selected command preparation while the exact table remains borrowed.
#[doc(hidden)]
#[must_use = "a selected port command preparation owns its decoded bytes"]
pub enum SelectedPortCommandPreparation<'table> {
    /// `nosuspend` observed the one pre-command busy snapshot.
    Busy,
    /// One OS-port command is fully admitted but remains dormant.
    Prepared(PreparedPortCommand<'table>),
    /// One linked IP tracer callback is admitted without a worker.
    Tracer(PreparedPortTracerCommand),
}

/// Original committed unlink observer source, completed outside trace loans.
#[doc(hidden)]
pub struct SelectedPortUnlinkCommit {
    sources: SelectedPortRetirement,
}

impl SelectedPortUnlinkCommit {
    /// Attempt the original observer once and retain its incident for retirement.
    #[doc(hidden)]
    pub fn finish_callbacks(mut self) -> (bool, SelectedPortRetirement) {
        let activation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.sources
                .observer_activity
                .as_ref()
                .is_some_and(|activity| activity.activate())
        }));
        let captured = match activation {
            Ok(captured) => captured,
            Err(incident) => {
                self.sources.observer_incident = Some(incident);
                self.sources
                    .observer_activity
                    .as_ref()
                    .is_some_and(|activity| activity.captured_activation())
            }
        };
        (captured, self.sources)
    }
}

impl PreparedPortUnlink<'_> {
    /// Whether this exact preparation will remove an original linked endpoint.
    #[doc(hidden)]
    pub fn removes_link(&self) -> bool {
        self.remove
    }

    /// Borrow the original table while lifecycle output is preadmitted.
    #[doc(hidden)]
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Remove only the canonical endpoint while retaining observer ownership.
    #[doc(hidden)]
    pub fn commit_canonical(self) -> SelectedPortUnlinkCommit {
        let Self {
            table,
            port_id,
            remove,
            caller,
            profile_activity,
        } = self;
        if remove {
            let removed = table.id_gen.unlink_selected_port(port_id, &caller);
            debug_assert!(removed, "an admitted unlink removes the original endpoint");
        }
        SelectedPortUnlinkCommit {
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: profile_activity,
            },
        }
    }

    /// Commit the admitted unlink while retaining observer sources for retirement.
    #[doc(hidden)]
    pub fn commit_contained(self) -> (bool, SelectedPortRetirement) {
        self.commit_canonical().finish_callbacks()
    }

    /// Remove the exact owner link without allocation or failure.
    /// Returns whether the committed callback captured a profile edge.
    pub fn commit(self) -> bool {
        let Self {
            table,
            port_id,
            remove,
            caller,
            profile_activity,
        } = self;
        let captured = profile_activity
            .as_ref()
            .is_some_and(|activity| activity.activate());
        if remove {
            let inserted = table.id_gen.unlink_selected_port(port_id, &caller);
            debug_assert!(
                inserted,
                "a prepared port unlink removes one live link once"
            );
        }
        captured
    }
}

/// Allocation-complete selected opaque-data replacement.
#[doc(hidden)]
#[must_use = "a prepared port-data write must commit or return its exact source"]
pub struct PreparedPortDataSet<'table> {
    table: &'table mut PortTable,
    port_id: u64,
    source: OwnedTerm,
}

impl PreparedPortDataSet<'_> {
    /// Recover the exact unpublished source and release table authority.
    pub fn into_source(self) -> OwnedTerm {
        self.source
    }

    /// Install the exact source and return the displaced owner for contained
    /// retirement after table authority is restored.
    pub fn commit(self) -> SelectedPortDataUpdate {
        let Self {
            table,
            port_id,
            source,
        } = self;
        let previous = table.port_data.insert(port_id, source);
        SelectedPortDataUpdate { previous }
    }
}

/// Selected preparation of one opaque-data replacement.
#[doc(hidden)]
#[must_use = "a selected port-data preparation retains its exact source"]
pub enum SelectedPortDataPreparation<'table> {
    /// The local port is already absent and no table state changed.
    Missing(OwnedTerm),
    /// The live table slot and its exact source are allocation-complete.
    Prepared(PreparedPortDataSet<'table>),
}

impl PreparedPortMonitor<'_> {
    /// Commit one already-validated monitor without allocation.
    #[doc(hidden)]
    pub fn commit(self, monitor: PortMonitor) {
        let Self {
            table,
            port_id,
            new_cohort,
        } = self;
        if let Some(mut monitors) = new_cohort {
            debug_assert!(monitors.capacity() >= 1);
            monitors.push(monitor);
            let displaced = table.monitored_by.insert(port_id, monitors);
            debug_assert!(displaced.is_none());
        } else {
            let monitors = table
                .monitored_by
                .get_mut(&port_id)
                .expect("a prepared selected monitor retains its target cohort");
            debug_assert!(monitors.len() < monitors.capacity());
            monitors.push(monitor);
        }
    }
}

impl PreparedPortMonitorNoproc<'_> {
    /// Queue the exact immediate DOWN without allocation.
    pub fn commit(self) {
        debug_assert!(
            self.table.pending_monitor_downs.len() < self.table.pending_monitor_downs.capacity()
        );
        self.table.pending_monitor_downs.push_back(self.down);
    }
}

impl PreparedPortDemonitor<'_> {
    /// Whether this terminal removes a monitor which is still active at its
    /// target port.
    #[must_use]
    pub fn was_active(&self) -> bool {
        self.monitor_position.is_some()
    }

    /// Remove the target half and recover any queued DOWN selected by `flush`.
    ///
    /// # Panics
    ///
    /// Panics if the retained monitor cohort or prepared removal position
    /// becomes invalid despite the exclusive table borrow.
    pub fn commit(self) -> Option<PortMonitorDown> {
        let Self {
            table,
            port_id,
            monitor_position,
            pending_down_position,
        } = self;
        if let (Some(port_id), Some(position)) = (port_id, monitor_position) {
            let monitors = table
                .monitored_by
                .get_mut(&port_id)
                .expect("a prepared port demonitor retains its target cohort");
            monitors.remove(position);
            if monitors.is_empty() {
                table.monitored_by.remove(&port_id);
            }
        }
        pending_down_position.and_then(|position| table.pending_monitor_downs.remove(position))
    }
}

struct SelectedPortOpenSlotCredit {
    counts: Arc<[AtomicUsize; 4]>,
    kind: SelectedPortSlotKind,
}
impl Drop for SelectedPortOpenSlotCredit {
    fn drop(&mut self) {
        let old = self.counts[self.kind as usize].fetch_sub(1, Ordering::AcqRel);
        assert!(old > 0, "an original open slot credit retires once");
    }
}

/// The original unpublished open reservation without a table loan.
#[doc(hidden)]
#[must_use = "the original open reservation must prepare or retire"]
pub struct DetachedPreparedPortOpenIdentity {
    table_identity: Arc<Notify>,
    port: DreamPort,
    owner: DreamPid,
    target: crate::ResidentPortOpen,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: SelectedPortOpenSlotCredit,
}

/// The original host-complete unpublished open, retained across callbacks.
#[doc(hidden)]
#[must_use = "the original completed open must publish or retire offloan"]
pub struct DetachedPreparedPortOpenCommit {
    table_identity: Arc<Notify>,
    port: DreamPort,
    owner: DreamPid,
    slot: PreparedPortOpenSlot,
    live_reservation: SelectedPortLiveReservation,
    slot_credit: SelectedPortOpenSlotCredit,
}

impl DetachedPreparedPortOpenIdentity {
    /// Borrow the original reserved Port identity.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Rejoin the exact original table before the once-only host effect.
    /// # Errors
    /// Returns this unchanged reservation when the supplied table is foreign.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original reservation"
    )]
    pub fn attach(self, table: &mut PortTable) -> Result<PreparedPortOpenIdentity<'_>, Self> {
        if !Arc::ptr_eq(&self.table_identity, &table.data_notify)
            || !Arc::ptr_eq(&self.slot_credit.counts, &table.open_slot_credits)
            || self.port.local_parts(&table.identity_domain).is_none()
        {
            return Err(self);
        }
        Ok(PreparedPortOpenIdentity {
            table,
            port: self.port,
            owner: self.owner,
            target: self.target,
            live_reservation: self.live_reservation,
            slot_credit: Some(self.slot_credit),
        })
    }
}

impl DetachedPreparedPortOpenCommit {
    /// Rejoin the exact original table for allocation-free publication.
    /// # Errors
    /// Returns this unchanged completed source when the table is foreign.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original completed source"
    )]
    pub fn attach(self, table: &mut PortTable) -> Result<PreparedPortOpenCommit<'_>, Self> {
        if !Arc::ptr_eq(&self.table_identity, &table.data_notify)
            || !Arc::ptr_eq(&self.slot_credit.counts, &table.open_slot_credits)
            || self.port.local_parts(&table.identity_domain).is_none()
        {
            return Err(self);
        }
        Ok(PreparedPortOpenCommit {
            table,
            port: self.port,
            owner: self.owner,
            slot: self.slot,
            live_reservation: self.live_reservation,
            slot_credit: Some(self.slot_credit),
        })
    }
}

impl<'table> PreparedPortOpenIdentity<'table> {
    /// Move the same reservation out of its table loan for callback parking.
    pub fn detach(self) -> DetachedPreparedPortOpenIdentity {
        let Self {
            table,
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        } = self;
        let slot_credit = slot_credit.unwrap_or_else(|| {
            let kind = match &target {
                crate::ResidentPortOpen::Spawn(_)
                | crate::ResidentPortOpen::FileDescriptor { .. }
                | crate::ResidentPortOpen::FileTracer { .. } => SelectedPortSlotKind::Os,
                crate::ResidentPortOpen::RamFile { .. } => SelectedPortSlotKind::Ram,
                crate::ResidentPortOpen::InetDriver { .. } => SelectedPortSlotKind::Inet,
                crate::ResidentPortOpen::IpTracer { .. } => SelectedPortSlotKind::Tracer,
            };
            table.open_slot_credits[kind as usize].fetch_add(1, Ordering::AcqRel);
            SelectedPortOpenSlotCredit {
                counts: Arc::clone(&table.open_slot_credits),
                kind,
            }
        });
        DetachedPreparedPortOpenIdentity {
            table_identity: Arc::clone(&table.data_notify),
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        }
    }

    /// Borrow the same original table for prepublication trace admission.
    /// The original unpublished Port must remain unpublished through this loan.
    #[doc(hidden)]
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Borrow the original driver name before host effects or Live publication.
    #[doc(hidden)]
    #[must_use]
    pub fn trace_driver_name(&self) -> &str {
        match &self.target {
            crate::ResidentPortOpen::Spawn(config)
            | crate::ResidentPortOpen::FileDescriptor { config, .. }
            | crate::ResidentPortOpen::FileTracer { config, .. } => config.port_name(),
            crate::ResidentPortOpen::RamFile { name, .. }
            | crate::ResidentPortOpen::InetDriver { name, .. }
            | crate::ResidentPortOpen::IpTracer { name, .. } => name,
        }
    }

    /// Borrow the fresh VM identity before any host or table-visible effect.
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Prepare the host-side port object without publishing the table slot.
    ///
    /// The upper frame calls this only after it has built the destination term
    /// and armed the exact lexical continuation. Failure drops every
    /// unpublished host resource and leaves the table unchanged.
    ///
    /// # Errors
    ///
    /// Reports the host open, spawn, descriptor setup, or listener failure as
    /// a typed port-open error. No live table slot is published on refusal.
    pub fn prepare_host(
        self,
        handle: &tokio::runtime::Handle,
    ) -> Result<PreparedPortOpenCommit<'table>, crate::ResidentPortOpenError> {
        use crate::ResidentPortOpen::{
            FileDescriptor, FileTracer, InetDriver, IpTracer, RamFile, Spawn,
        };

        let Self {
            table,
            port,
            owner,
            target,
            live_reservation,
            slot_credit,
        } = self;
        let slot = match target {
            Spawn(config) => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let signals = signals.with_profile_activity(Arc::clone(&table.profile_activity));
                let mut port_object = Port::spawn_with_pending_counter(
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                    &table.environment,
                )
                .map_err(Self::map_open_io)?;
                port_object.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(port_object)
            }
            FileTracer { config, path } => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let mut file = Port::open_trace_file(
                    &path,
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                )
                .map_err(Self::map_open_io)?;
                file.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(file)
            }
            FileDescriptor {
                input,
                output,
                config,
            } => {
                let signals = PortDeliverySignals::shared(
                    Arc::clone(&table.data_notify),
                    Arc::clone(&table.pending_messages),
                    Arc::clone(&table.io_accounting),
                );
                let signals = signals.with_profile_activity(Arc::clone(&table.profile_activity));
                let mut port_object = Port::open_fd_with_pending_counter(
                    input,
                    output,
                    &config,
                    port.clone(),
                    owner.clone(),
                    handle,
                    signals,
                )
                .map_err(Self::map_open_io)?;
                port_object.bind_profile_activity(Arc::clone(&table.profile_activity));
                PreparedPortOpenSlot::Os(port_object)
            }
            RamFile {
                binary_mode, name, ..
            } => PreparedPortOpenSlot::Ram(RamFilePort::with_open_name(binary_mode, name)),
            InetDriver {
                protocol,
                binary_mode,
                name,
                ..
            } => PreparedPortOpenSlot::Inet(
                InetDriverPort::new(protocol, name, binary_mode).with_activity_source(
                    dreamvm_resources::port_profile::PortActivitySource::new(
                        port.clone(),
                        Arc::clone(&table.profile_activity),
                    ),
                ),
            ),
            IpTracer {
                listen_port,
                queue_size,
                fill_always,
                name,
                ..
            } => {
                let listener =
                    std::net::TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, listen_port))
                        .map_err(Self::map_open_io)?;
                let tracer = IpTracerPort::listen_selected(listener, queue_size, fill_always)
                    .map_err(Self::map_open_io)?;
                PreparedPortOpenSlot::Tracer { tracer, name }
            }
        };
        Ok(PreparedPortOpenCommit {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        })
    }

    fn map_open_io(error: std::io::Error) -> crate::ResidentPortOpenError {
        if error.kind() == std::io::ErrorKind::OutOfMemory {
            crate::ResidentPortOpenError::SystemLimit
        } else if let Some(errno) = error.raw_os_error() {
            crate::ResidentPortOpenError::Errno(errno)
        } else {
            crate::ResidentPortOpenError::Einval
        }
    }
}

impl PreparedPortOpenCommit<'_> {
    /// Move the same reservation out of its table loan for callback parking.
    pub fn detach(self) -> DetachedPreparedPortOpenCommit {
        let Self {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        } = self;
        let slot_credit = slot_credit.unwrap_or_else(|| {
            let kind = match &slot {
                PreparedPortOpenSlot::Os(_) => SelectedPortSlotKind::Os,
                PreparedPortOpenSlot::Ram(_) => SelectedPortSlotKind::Ram,
                PreparedPortOpenSlot::Inet(_) => SelectedPortSlotKind::Inet,
                PreparedPortOpenSlot::Tracer { .. } => SelectedPortSlotKind::Tracer,
            };
            table.open_slot_credits[kind as usize].fetch_add(1, Ordering::AcqRel);
            SelectedPortOpenSlotCredit {
                counts: Arc::clone(&table.open_slot_credits),
                kind,
            }
        });
        DetachedPreparedPortOpenCommit {
            table_identity: Arc::clone(&table.data_notify),
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        }
    }

    /// Publish the pre-reserved table slot without allocation.
    ///
    /// # Panics
    ///
    /// Panics if the prepared identity is foreign to its table or the fresh
    /// slot is already occupied, violating open-admission invariants.
    pub fn commit(self) -> DreamPort {
        self.commit_with_inheritance(|| {})
    }

    /// Commit original trace inheritance before the same Port becomes Live.
    /// The caller retains the original trace guard from preparation to commit.
    #[doc(hidden)]
    pub fn commit_with_trace(
        self,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        birth: &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
    ) -> DreamPort {
        let domain = self.table.identity_domain.clone();
        self.commit_with_inheritance(|| sessions.commit_selected_port_trace_birth(birth, &domain))
    }

    fn commit_with_inheritance(self, inherit: impl FnOnce()) -> DreamPort {
        let Self {
            table,
            port,
            owner,
            slot,
            live_reservation,
            slot_credit,
        } = self;
        let key = port
            .local_parts(&table.identity_domain)
            .expect("a prepared selected port identity belongs to its table");
        let original_owner = owner.clone();
        match slot {
            PreparedPortOpenSlot::Os(port_object) => {
                let displaced = table.ports.insert(key, port_object);
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Ram(ram_file) => {
                let displaced = table.ram_files.insert(key, (ram_file, port.clone(), owner));
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Inet(driver) => {
                let displaced = table
                    .inet_drivers
                    .insert(key, (driver, port.clone(), owner, None));
                debug_assert!(displaced.is_none());
            }
            PreparedPortOpenSlot::Tracer { tracer, name } => {
                let displaced = table
                    .ip_tracers
                    .insert(key, (tracer, port.clone(), owner, name));
                debug_assert!(displaced.is_none());
            }
        }
        inherit();
        live_reservation.commit(key, &port, &original_owner);
        drop(slot_credit);
        port
    }
}

/// Committed selected close whose displaced opaque data remains owned.
#[doc(hidden)]
#[must_use = "the displaced port-data source must retire under containment"]
pub struct SelectedClosedPort {
    driver_retirement: Option<SelectedPortDriverRetirement>,
    live_close_observer: Option<crate::port_id::SelectedPortLiveRetirement>,
    deferred_os_port: Option<Port>,
    callbacks_pending: bool,
    port: DreamPort,
    owner: DreamPid,
    port_data: Option<OwnedTerm>,
    classic_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    close_incident: Option<Box<dyn std::any::Any + Send>>,
    observer_incident: Option<Box<dyn std::any::Any + Send>>,
    observer_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

/// Original sources retired after one canonical port operation.
/// This carrier has no execution coordinates or resumption authority.
#[doc(hidden)]
#[must_use = "displaced port sources must retire outside table and heap loans"]
pub struct SelectedPortRetirement {
    driver_retirement: Option<SelectedPortDriverRetirement>,
    closing_name_route: Option<crate::port_id::SelectedPortLiveRetirement>,
    port_data: Option<OwnedTerm>,
    classic_resource: Option<dreamvm_bif_inet::ClassicPortResource>,
    close_incident: Option<Box<dyn std::any::Any + Send>>,
    observer_incident: Option<Box<dyn std::any::Any + Send>>,
    observer_activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
}

// Only displaced driver owners enter this existing cold retirement carrier.
// The original OS close remains a callback in SelectedClosedPort; a natural
// Failed ACCEPT preparation retains its original sources in the existing
// selected retirement carrier. No future, lifecycle credit or admission drops
// while the Port table is borrowed.
#[derive(Default)]
struct ClassicAcceptPreparation {
    plan: Option<dreamvm_bif_inet::ClassicBirthPlan>,
    lifecycle: Option<dreamvm_resources::trace_lifecycle::TraceLifecyclePermit>,
    slot: Option<PreparedClassicAsyncAcceptSlot>,
    admission: Option<PreparedClassicPortAdmission>,
    operation: Option<PendingClassicAsyncAccept>,
    directory: Option<Arc<dreamvm_process::PidDirectory>>,
    handle: Option<tokio::runtime::Handle>,
    completion_credit: Option<PendingPortDeliveryCredit>,
}
impl ClassicAcceptPreparation {
    fn retire(self) -> std::thread::Result<()> {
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

// OS EOF retains the already terminated driver here without closing it again.
// Keep the actual owner inline: withdrawal must not allocate a replacement
// box after canonical membership has already been removed.
#[allow(clippy::large_enum_variant)]
enum SelectedPortDriverRetirement {
    ClassicAccepts(ClassicPortOperations, Vec<ClassicAsyncAcceptState>),
    ClassicAcceptPreparation(ClassicAcceptPreparation),
    Os(Port),
    Ram(RamFilePort),
    Inet(InetDriverPort, Option<inet_async::ClassicIoWait>),
    Ip(IpTracerPort, String),
    TracerCommandFrame(PreparedTracerFrame),
    RefusedCommandStart(crate::port::SelectedPortWriteStart),
    DormantCommand(crate::port::PreparedSelectedPortWrite),
    AcceptedCommand(SelectedTracePortCommitOutcome),
}

impl SelectedPortDriverRetirement {
    fn retire(self) -> std::thread::Result<()> {
        match self {
            Self::ClassicAcceptPreparation(source) => source.retire(),
            Self::ClassicAccepts(accepts, sources) => {
                let mut first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(accepts.retired_io)
                }))
                .err();
                for operation in accepts.io {
                    PortTable::retain_first_incident(&mut first, operation.retire());
                }
                for source in sources {
                    PortTable::retain_first_incident(
                        &mut first,
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source))),
                    );
                }
                for operation in accepts.operations {
                    PortTable::retain_first_incident(&mut first, operation.retire());
                }
                first.map_or(Ok(()), Err)
            }
            Self::RefusedCommandStart(source) => source.retire(),
            Self::DormantCommand(source) => source.retire(),
            Self::AcceptedCommand(source) => source.retire(),
            Self::TracerCommandFrame(frame) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(frame)))
            }
            Self::Os(port) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))),
            Self::Ram(port) => {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            }
            Self::Inet(port, future) => {
                let mut first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(future))).err();
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))),
                );
                first.map_or(Ok(()), Err)
            }
            Self::Ip(port, name) => {
                let mut first =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port))).err();
                PortTable::retain_first_incident(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(name))),
                );
                first.map_or(Ok(()), Err)
            }
        }
    }
}

impl SelectedPortRetirement {
    fn accepted_command(source: SelectedTracePortCommitOutcome) -> Self {
        Self {
            driver_retirement: Some(SelectedPortDriverRetirement::AcceptedCommand(source)),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    fn classic_accept_preparation(source: ClassicAcceptPreparation) -> Self {
        Self {
            driver_retirement: Some(SelectedPortDriverRetirement::ClassicAcceptPreparation(
                source,
            )),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    pub(crate) fn write_sources(
        refused: Option<crate::port::SelectedPortWriteStart>,
        activity: Option<Arc<crate::profile_activity::PortActivityToken>>,
        activation: Option<Box<dyn std::any::Any + Send>>,
        wake: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self {
            driver_retirement: refused.map(SelectedPortDriverRetirement::RefusedCommandStart),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: wake,
            observer_incident: activation,
            observer_activity: activity,
        }
    }

    fn callback_sources(
        frame: Option<PreparedTracerFrame>,
        activity: Arc<crate::profile_activity::PortActivityToken>,
        activation: Option<Box<dyn std::any::Any + Send>>,
        callback: Option<Box<dyn std::any::Any + Send>>,
    ) -> Self {
        Self {
            driver_retirement: frame.map(SelectedPortDriverRetirement::TracerCommandFrame),
            closing_name_route: None,
            port_data: None,
            classic_resource: None,
            close_incident: callback,
            observer_incident: activation,
            observer_activity: Some(activity),
        }
    }

    /// Borrow the old opaque port-data source for inspection.
    #[must_use]
    pub fn as_ref(&self) -> Option<&OwnedTerm> {
        self.port_data.as_ref()
    }
    /// Whether this carrier owns no displaced source.
    #[must_use]
    pub fn is_none(&self) -> bool {
        self.driver_retirement.is_none()
            && self.closing_name_route.is_none()
            && self.port_data.is_none()
            && self.classic_resource.is_none()
            && self.close_incident.is_none()
            && self.observer_incident.is_none()
            && self.observer_activity.is_none()
    }
    /// Whether this carrier owns a displaced source.
    #[must_use]
    pub fn is_some(&self) -> bool {
        !self.is_none()
    }
    /// Retire each source independently after restoring lexical authority.
    ///
    /// # Errors
    /// Returns the first incident after attempting both source retirements.
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            driver_retirement,
            closing_name_route,
            port_data,
            classic_resource,
            close_incident,
            observer_incident,
            observer_activity,
        } = self;
        let mut first = observer_incident;
        let mut retain = |result: std::thread::Result<()>| {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        };
        if let Some(incident) = close_incident {
            retain(Err(incident));
        }
        if let Some(driver) = driver_retirement {
            retain(driver.retire());
        }
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(port_data),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(classic_resource),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(observer_activity),
        )));
        retain(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(closing_name_route),
        )));
        match first {
            Some(incident) => Err(incident),
            None => Ok(()),
        }
    }
}

/// Original physical shutdown sources, withdrawn after the trace fence admits.
#[doc(hidden)]
#[must_use = "physical shutdown callbacks and sources must retire after guards"]
pub struct SelectedPortShutdown {
    callbacks_pending: bool,
    live_close_observer: Option<crate::port_id::SelectedPortLiveRetirement>,
    port: DreamPort,
    os_port: Option<Port>,
    sources: SelectedPortRetirement,
}

impl SelectedPortShutdown {
    /// Finish the original descriptor through its admitting runtime, then
    /// retire every displaced source independently outside registry guards.
    ///
    /// # Errors
    /// Returns the first callback or source retirement incident.
    pub fn finish(mut self) -> std::thread::Result<()> {
        let mut first = self.finish_callbacks().err();
        if let Err(incident) = self.retire() {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Attempt physical callbacks once, retaining every displaced owner.
    ///
    /// # Errors
    /// Returns the first callback incident after attempting every callback.
    pub fn finish_callbacks(&mut self) -> std::thread::Result<()> {
        if !std::mem::take(&mut self.callbacks_pending) {
            return Ok(());
        }
        if let Some(mut observer) = self.live_close_observer.take() {
            self.sources.observer_incident = observer.notify_observer().err();
            self.sources.closing_name_route = Some(observer);
        }
        if let Some(resource) = &self.sources.classic_resource {
            self.sources.close_incident =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    resource.close_with_reason(&normal_owned_down_reason())
                }))
                .and_then(|result| result)
                .err();
        }
        if let Some(mut port) = self.os_port.take() {
            self.sources.close_incident =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    port.close_on_admitting_runtime()
                }))
                .err();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            {
                if self.sources.close_incident.is_none() {
                    self.sources.close_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        let mut first = self.sources.observer_incident.take();
        if let Some(incident) = self.sources.close_incident.take() {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Retire each original source after physical callbacks and service removal.
    ///
    /// # Errors
    /// Returns the first source retirement incident.
    ///
    /// # Panics
    /// Panics if the original callbacks have not completed.
    pub fn retire(self) -> std::thread::Result<()> {
        assert!(
            !self.callbacks_pending && self.os_port.is_none() && self.live_close_observer.is_none(),
            "physical shutdown callbacks precede retirement"
        );
        self.sources.retire()
    }

    /// Exact full Port retained from the original table seat.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Whether the original opaque port data remains retained.
    #[must_use]
    pub fn has_port_data(&self) -> bool {
        self.sources.port_data.is_some()
    }
}

impl SelectedClosedPort {
    /// Attempt each accepted close callback once, after registry guards end.
    /// Incidents remain in this original result for independent retirement.
    /// OS descriptor work uses the runtime captured when that port opened;
    /// classic backing closes synchronously. No entered runtime is required.
    #[doc(hidden)]
    pub fn finish_close_callbacks(&mut self, reason: &OwnedTerm) -> bool {
        if !std::mem::take(&mut self.callbacks_pending) {
            return self
                .observer_activity
                .as_ref()
                .is_some_and(|activity| activity.captured_activation());
        }
        let captured = if let Some(activity) = &self.observer_activity {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| activity.activate())) {
                Ok(captured) => captured,
                Err(incident) => {
                    self.observer_incident = Some(incident);
                    activity.captured_activation()
                }
            }
        } else {
            false
        };
        if let Some(observer) = self.live_close_observer.as_mut()
            && let Err(incident) = observer.notify_observer()
        {
            if self.observer_incident.is_none() {
                self.observer_incident = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
        if let Some(resource) = &self.classic_resource {
            self.close_incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                resource.close_with_reason(reason)
            }))
            .and_then(|result| result)
            .err();
        }
        if let Some(mut port) = self.deferred_os_port.take() {
            self.close_incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                port.close_on_admitting_runtime()
            }))
            .err();
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(port)))
            {
                if self.close_incident.is_none() {
                    self.close_incident = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        captured
    }

    /// Transfer the exact Closing route to the original accepted Home header.
    /// The caller must finish exact name cleanup before retiring this token.
    ///
    /// # Panics
    /// Panics if the original accepted close callbacks have not finished.
    #[doc(hidden)]
    pub fn take_closing_name_route(
        &mut self,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        assert!(
            !self.callbacks_pending,
            "original callbacks finish before source handoff"
        );
        self.live_close_observer.take()
    }

    /// Split committed identities from all sources awaiting retirement.
    ///
    /// # Panics
    /// Panics if the accepted close callbacks have not finished.
    pub fn into_parts(self) -> (DreamPort, DreamPid, SelectedPortRetirement) {
        assert!(
            !self.callbacks_pending && self.deferred_os_port.is_none(),
            "accepted close callbacks finish before source retirement"
        );
        (
            self.port,
            self.owner,
            SelectedPortRetirement {
                driver_retirement: self.driver_retirement,
                closing_name_route: self.live_close_observer,
                port_data: self.port_data,
                classic_resource: self.classic_resource,
                close_incident: self.close_incident,
                observer_incident: self.observer_incident,
                observer_activity: self.observer_activity,
            },
        )
    }

    /// Retire displaced sources outside port-table and process-heap loans.
    ///
    /// # Errors
    /// Returns the first contained source-drop incident after retiring all sources.
    pub fn retire_port_data(self) -> std::thread::Result<()> {
        self.into_parts().2.retire()
    }
}

/// Selected natural-removal result with exact displaced opaque data.
#[doc(hidden)]
#[must_use = "the displaced port-data source must retire under containment"]
pub struct SelectedPortRemoval {
    removed: bool,
    callbacks_pending: bool,
    sources: SelectedPortRetirement,
}

impl SelectedPortRemoval {
    /// Attempt the original observer only after table and registry loans end.
    #[doc(hidden)]
    pub fn finish_callbacks(&mut self) {
        if std::mem::take(&mut self.callbacks_pending)
            && let Some(observer) = self.sources.closing_name_route.as_mut()
            && let Err(incident) = observer.notify_observer()
        {
            self.sources.observer_incident = Some(incident);
        }
    }

    /// Transfer the already observed first incident into the original upper header.
    #[doc(hidden)]
    pub fn take_observer_incident(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        self.sources.observer_incident.take()
    }

    /// Move the original Closing route after its observer callback is attempted.
    ///
    /// # Panics
    /// Panics if the original callback is still pending.
    #[doc(hidden)]
    pub fn take_closing_name_route(
        &mut self,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        assert!(
            !self.callbacks_pending,
            "natural observer finishes before route handoff"
        );
        self.sources.closing_name_route.take()
    }

    /// Split the verdict from the exact displaced driver and data sources.
    ///
    /// # Panics
    /// Panics if the original observer callback is still pending.
    pub fn into_parts(self) -> (bool, SelectedPortRetirement) {
        assert!(
            !self.callbacks_pending,
            "natural observer finishes before source retirement"
        );
        (self.removed, self.sources)
    }

    /// Finish the observer and retire each original source outside table loans.
    ///
    /// # Errors
    /// Returns the first contained source or observer incident.
    pub fn retire_port_data(mut self) -> std::thread::Result<()> {
        self.finish_callbacks();
        self.sources.retire()
    }
}

/// The original bang-close acknowledgement and its existing FIFO credit.
#[doc(hidden)]
pub struct PreparedPortClosedDelivery {
    delivery: SelectedPortDelivery,
    credit: PendingPortDeliveryCredit,
}

impl PreparedPortClosedDelivery {
    /// Publish this exact retained acknowledgement without queue growth.
    #[doc(hidden)]
    pub fn commit(self, table: &mut PortTable) {
        self.credit.consume(table);
        assert!(table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity());
        table
            .pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::Driver(self.delivery));
    }

    /// Retire the original delivery outside table and trace loans.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let result = self.delivery.retire();
        drop(self.credit);
        result
    }
}

impl PreparedPortClose<'_> {
    /// Borrow the retained table for non-lifecycle trace publication before
    /// this exact close commits. The caller must leave this port live.
    pub fn table_for_traces(&mut self) -> &mut PortTable {
        &mut *self.table
    }

    /// Retain the already admitted bang acknowledgement through a trace callback.
    #[doc(hidden)]
    pub fn defer_closed_delivery(&mut self) -> PreparedPortClosedDelivery {
        assert!(
            self.deliver_closed,
            "only the original bang close owns this acknowledgement"
        );
        let reserved = self
            .table
            .pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        assert!(
            self.table.pending_port_deliveries.len() + reserved
                < self.table.pending_port_deliveries.capacity()
        );
        self.deliver_closed = false;
        PreparedPortClosedDelivery {
            delivery: SelectedPortDelivery {
                port: self.port.clone(),
                owner: self.owner.clone(),
                binary_mode: false,
                owner_linked: false,
                message: PortMessage::Closed,
            },
            credit: PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.table.pending_port_delivery_credits),
                armed: true,
            },
        }
    }

    /// Exact live port selected by this close.
    #[must_use]
    pub fn port(&self) -> &DreamPort {
        &self.port
    }

    /// Borrow the complete original link cohort captured before close.
    #[must_use]
    pub fn links(&self) -> &[DreamPid] {
        &self.links
    }

    /// Keep only surviving recipients while the original graph remains
    /// untouched until the complete upper fanout preparation succeeds.
    pub(crate) fn exclude_broken_link(&mut self, subject: &DreamPid) {
        self.links.retain(|pid| pid != subject);
    }

    /// Commit the prequalified broken endpoint immediately before close.
    pub(crate) fn commit_broken_link(&mut self, subject: &DreamPid) {
        let id = self
            .port
            .local_parts(&self.table.identity_domain)
            .expect("a prepared close retains its original Port domain");
        self.table.id_gen.unlink_selected_port(id, subject);
    }

    /// Consume this exact table borrow and close the prepared live port.
    ///
    /// The guard retains the sole mutable table authority between preparation
    /// and commit. No caller can remove the port, add a monitor, or consume the
    /// reserved pending-DOWN capacity while it prepares the owner route.
    #[doc(hidden)]
    pub fn commit(self, reason: &OwnedTerm) -> (SelectedClosedPort, bool) {
        let mut closed = self.commit_canonical(reason);
        let captured = closed.finish_close_callbacks(reason);
        (closed, captured)
    }

    /// Withdraw canonical membership and queue the admitted DOWN cohort only.
    /// The returned source must finish callbacks after registry guards end.
    #[doc(hidden)]
    pub fn commit_canonical(self, reason: &OwnedTerm) -> SelectedClosedPort {
        let Self {
            table,
            port,
            owner,
            links: _,
            deliver_closed,
            profile_activity,
            accept_sources,
        } = self;
        let mut closed = table.commit_prepared_port_close(port, owner, reason, accept_sources);
        closed.observer_activity = Some(profile_activity);
        closed.callbacks_pending = true;
        if deliver_closed {
            debug_assert!(
                table.pending_port_deliveries.len() < table.pending_port_deliveries.capacity()
            );
            table
                .pending_port_deliveries
                .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                    port: closed.port.clone(),
                    owner: closed.owner.clone(),
                    binary_mode: false,
                    owner_linked: false,
                    message: PortMessage::Closed,
                }));
        }
        closed
    }
}

// ---------------------------------------------------------------------------
// PortTable
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum SelectedPortSlotKind {
    Os,
    Ram,
    Inet,
    Tracer,
}

/// Per-scheduler registry of all open ports.
///
/// The table maps each validated local port's compact numeric ID to the
/// [`Port`] struct. This allows O(1) lookup while retained identities keep
/// their DREAM wrapper provenance.
///
/// Each scheduler owns one table. Their [`PortIdGenerator`] clones share a
/// node-wide atomic sequence, keeping identities unique across the VM without
/// making port operations contend on a shared table.
///
/// ## Port-data wakeup notify
///
/// `data_notify` is a `tokio::sync::Notify` shared with every reader task
/// spawned by this table.  A reader task fires `notify_one()` after each
/// successful channel send. The scheduler's `park_until_next_timer` awaits
/// it (via `select!`) so the thread wakes immediately when port data arrives
/// rather than sleeping until the next timer deadline.
pub struct PortTable {
    /// Original scheduler home, immutable before every birth admission.
    home: usize,
    /// VM identity shared with Store-backed scheduler siblings.
    identity_domain: VmIdentityDomain,
    /// Environment inherited by children spawned from this VM.
    environment: Arc<EnvStore>,
    /// VM-owned aggregate used by `statistics(io)`.
    io_accounting: Arc<IoAccounting>,
    ports: HashMap<u64, Port>,
    // Capacity credits belong to the original detached reservations.
    open_slot_credits: Arc<[AtomicUsize; 4]>,
    /// IP-tracer ports keyed by numeric port ID.
    ///
    /// These are `dbg:trace_port(ip, ...)` tracer ports: a process traced with
    /// `erlang:trace(Pid, true, [{tracer, Port}])` where `Port` is an
    /// IP-tracer routes its trace events here, where each is `term_to_binary`-
    /// framed (the OTP IP-tracer wire format) and written to the remote
    /// `dbg:trace_client(ip, ...)` socket. Held in a separate map from OS
    /// `Port`s because they have no child process or stdout reader: they are
    /// pure trace-event sinks.
    ///
    /// OTP: the IP tracer is an entry in the same port table as spawn ports;
    /// DREAM separates the two backing maps but shares the `PortIdGenerator`
    /// so the ID spaces do not collide.
    ip_tracers: HashMap<u64, (IpTracerPort, DreamPort, DreamPid, String)>,
    /// In-VM `ram_file_drv` ports keyed by numeric port ID.
    ///
    /// These back `file:open(Bin, [ram, ...])` and
    /// `erl_tar:extract({binary, _}, ...)`. Like IP tracers they have no child
    /// process; each holds an in-memory byte buffer driven by the binary
    /// `ram_file_drv` command protocol. `port_command/2` runs the command
    /// synchronously and queues a reply, which [`Self::drain_port_messages`]
    /// delivers to the owner as `{Port, {data, Reply}}`. Stored alongside the
    /// owner's [`DreamPort`] / [`DreamPid`] wrappers for drain and owner-exit
    /// cleanup.
    ///
    /// OTP: `ram_file_drv` is a linked-in driver in the same port table as
    /// spawn ports; DREAM separates the backing maps but shares the
    /// `PortIdGenerator` so the ID spaces do not collide.
    ram_files: HashMap<u64, (RamFilePort, DreamPort, DreamPid)>,
    /// Selected linked TCP and UDP driver descriptors keyed by BEAM Port ID.
    inet_drivers: HashMap<
        u64,
        (
            InetDriverPort,
            DreamPort,
            DreamPid,
            Option<PendingClassicAsyncIo>,
        ),
    >,
    classic_ports: HashMap<u64, ClassicPortSeat>,
    // Derived only from operations installed in original Live listener seats.
    // Detached polls, reserved capacity and completed FIFO work are excluded.
    installed_classic_accepts: usize,
    // Derived only from accepted linked I/O currently in original descriptor
    // seats. Detached polling and ready deliveries are excluded.
    installed_classic_io: usize,
    /// Retained selected port-worker edges, shared with admitted OS workers.
    profile_activity: Arc<crate::profile_activity::PortProfileJournal>,
    /// Per-port opaque data slot (`erlang:port_set_data/2` /
    /// `erlang:port_get_data/1`).
    ///
    /// OTP gives every port one opaque term slot, initialised to `undefined`
    /// (`erts_init_port_data`). `inet_db` uses it to stamp a socket port with
    /// its inet module (`register_socket/2` / `lookup_socket/1`). DREAM stores
    /// the term under an immutable runtime owner so it outlives the setting
    /// process's heap and GC; a key absent from this map means the port has its
    /// default `undefined` data. The selected runtime uses [`OwnedTerm`]
    /// directly, while the default runtime preserves its arena-detached
    /// storage. The map is keyed by the same numeric port ID as `ports` /
    /// `ip_tracers` / `ram_files`, and entries are dropped when the port is
    /// removed.
    ///
    /// OTP source: `erts_init_port_data` (init), `port_set_data_2`,
    /// `port_get_data_1`.
    port_data: HashMap<u64, RetainedPortData>,

    id_gen: PortIdGenerator,
    membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership>,
    /// Pending owner-delivery messages across OS and linked-in ports.
    ///
    /// Reader tasks increment this after queueing an OS-port message; ram-file
    /// commands increment it when they queue a reply. The scheduler slot uses a
    /// relaxed read as the default-empty fast gate before it scans port maps.
    pending_messages: Arc<AtomicUsize>,
    /// Shared wakeup notifier fired by port reader tasks on every data arrival.
    ///
    /// Exposed via [`Self::data_notify`] so the scheduler can await it when
    /// parked with no runnable processes but open ports exist.
    data_notify: Arc<Notify>,

    busy_suspends: VecDeque<SelectedBusyPortSuspend>,
    /// Processes monitoring each port (`erlang:monitor(port, PortOrName)`),
    /// keyed by the port's numeric id. The target half of a port monitor; the
    /// origin half lives on the monitoring process
    /// (`dreamvm_process::ProcessRareState::port_monitors_out`).
    ///
    /// Drives `port_info(P, monitored_by)` (the observer pids) and the
    /// port-death DOWN: each port-removal path drains this set and hands the
    /// entries back so the caller delivers `{'DOWN', Ref, port, Object, Reason}`
    /// to every observer. Keyed by numeric id (not stored on the per-type port
    /// structs) so spawn, ram_file, and IP-tracer ports share one uniform set.
    ///
    /// OTP: the port's monitor tree (`ERTS_P_LT_MONITORS`), walked by
    /// `erts_bld_port_info` for `monitored_by` and by `terminate_port` to fire
    /// the DOWNs.
    monitored_by: HashMap<u64, Vec<PortMonitor>>,
    /// `port` monitor DOWNs produced this slot by a terminating monitored port,
    /// pending delivery to their observers.
    ///
    /// Each ordinary port-removal path ([`Self::close_port`] and
    /// [`Self::remove_port`]) drains the dying port's
    /// [`Self::monitored_by`] set into this queue, tagging each entry with the
    /// death reason that path carries. The scheduler drains it via
    /// [`Self::guard_monitor_downs`] and delivers
    /// `{'DOWN', Ref, port, Object, Reason}` to each observer: the single
    /// delivery site for all three death modes, mirroring the
    /// [`Self::busy_suspends`] hand-off.
    ///
    /// The default discard path and selected source-return path scavenge this
    /// queue for `demonitor(Ref, [flush])`: a DOWN that has been dequeued from
    /// [`Self::monitored_by`] but not yet delivered is neither in the observer's
    /// mailbox nor in the monitor set, so a flush that swept only those two
    /// would let a spurious DOWN land afterwards.
    pending_monitor_downs: VecDeque<PortMonitorDown>,
    pending_monitor_down_credits: Arc<AtomicUsize>,
    /// Selected host-owned deliveries staged before destination construction.
    pending_port_deliveries: VecDeque<SelectedPortDeliveryEntry>,
    /// Outstanding original Connected capacity, never pending live membership.
    pending_port_delivery_credits: Arc<AtomicUsize>,
    /// Selected unit-test fault at the exact reserve-before-close boundary.
    #[cfg(any(test, feature = "fault-inject"))]
    fail_next_monitor_down_reservation: bool,
    /// Refuse the original linked backing preparation before ownership moves.
    #[cfg(any(test, feature = "fault-inject"))]
    fail_next_linked_backing_preparation: bool,
    /// Selected fault after one withdrawn OS port arms descriptor closure.
    #[cfg(test)]
    fail_next_shutdown_port_close: bool,
    /// Selected unit-test fault at the exact reserve-before-delivery boundary.
    #[cfg(test)]
    fail_next_port_delivery_reservation: bool,
    /// Selected unit-test fault at the exact reserve-before-data boundary.
    #[cfg(test)]
    fail_next_port_data_reservation: bool,
    /// Selected unit-test fault at the exact reserve-before-monitor boundary.
    #[cfg(test)]
    fail_next_port_monitor_reservation: bool,
    /// Selected unit-test fault at the exact reserve-before-open boundary.
    #[cfg(test)]
    fail_next_port_slot_reservation: bool,
    /// Selected unit-test fault before a busy-suspend event can become due.
    #[cfg(test)]
    fail_next_busy_suspend_reservation: bool,
    /// Selected unit-test fault before a live owner link can be removed.
    #[cfg(test)]
    fail_next_owner_unlink_reservation: bool,
}

impl Drop for PortTable {
    fn drop(&mut self) {
        self.profile_activity.close_and_cancel();
        for id in self.ports.keys() {
            self.id_gen.retire_selected_port(*id);
        }
        for id in self.ram_files.keys() {
            self.id_gen.retire_selected_port(*id);
        }
        for id in self.inet_drivers.keys() {
            self.id_gen.retire_selected_port(*id);
        }
        for id in self.ip_tracers.keys() {
            self.id_gen.retire_selected_port(*id);
        }
        // Terminal withdrawal leaves no installed listener seats, including
        // canceled operations still retained by the original closing carrier.
        {
            self.installed_classic_accepts = 0;
        }
        for (id, seat) in self.classic_ports.drain() {
            let ClassicPortSeat::Live { resource, .. } = seat else {
                continue;
            };
            self.id_gen.retire_selected_port(id);
            let close = resource.close_with_reason(&normal_owned_down_reason());
            let retired = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(resource)));
            for incident in [close.err(), retired.err()].into_iter().flatten() {
                if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
    }
}

/// The DOWN object of a `port` monitor: what appears in the fourth position of
/// `{'DOWN', Ref, port, Object, Reason}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortDownObject {
    /// A by-handle monitor: the object is the port itself.
    Handle(DreamPort),
    /// A by-name monitor: the object is `{Name, node()}`, not the bare port
    /// (mirroring a by-name process monitor). The node is the local node,
    /// supplied by the delivery site when it builds the term.
    Name(AtomIndex),
}

/// Scalar retirement fence for one original owner-exit Home operation.
/// It holds no reason, result, process word, or table authority.
#[doc(hidden)]
#[derive(Clone)]
pub struct PortOwnerExitReceipt(Arc<PortOwnerExitReceiptState>);

struct PortOwnerExitReceiptState {
    settled: std::sync::atomic::AtomicU8,
    released: std::sync::atomic::AtomicBool,
    source_notify: Arc<Notify>,
    target_notify: std::sync::Mutex<Option<Arc<Notify>>>,
    wake_incident: std::sync::Mutex<Option<Box<dyn std::any::Any + Send>>>,
}

impl Drop for PortOwnerExitReceiptState {
    fn drop(&mut self) {
        // A withdrawn source can no longer absorb the observer incident. Never
        // unwind from the acknowledgement token's destructor a second time.
        if let Some(incident) = self
            .wake_incident
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            && let Err(replacement) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
        {
            std::mem::forget(replacement);
        }
    }
}

impl std::fmt::Debug for PortOwnerExitReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortOwnerExitReceipt")
            .finish_non_exhaustive()
    }
}

impl PortOwnerExitReceipt {
    /// Admit the scalar fence before transferring the original Home request.
    #[must_use]
    pub fn new(source_notify: Arc<Notify>) -> Self {
        Self(Arc::new(PortOwnerExitReceiptState {
            settled: std::sync::atomic::AtomicU8::new(0),
            released: std::sync::atomic::AtomicBool::new(false),
            source_notify,
            target_notify: std::sync::Mutex::new(None),
            wake_incident: std::sync::Mutex::new(None),
        }))
    }

    /// Bind the original target wake before its accepted close callback.
    ///
    /// # Panics
    /// Panics if a retained operation is moved to a different table Home.
    pub fn bind_target(&self, notify: &Arc<Notify>) {
        let mut target = self
            .0
            .target_notify
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(previous) = target.as_ref() {
            assert!(
                Arc::ptr_eq(previous, notify),
                "owner exit retains its original Home"
            );
        } else {
            *target = Some(Arc::clone(notify));
        }
    }

    /// Record effect completion or source withdrawal after all target loans.
    pub fn settle(&self) {
        if self
            .0
            .settled
            .compare_exchange(
                0,
                1,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
        {
            if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.0.source_notify.notify_one();
            })) {
                *self
                    .0
                    .wake_incident
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(incident);
            }
            // Publish completion only after retaining any wake incident. An
            // early wake observes Pending and uses the existing terminal retry.
            self.0
                .settled
                .store(2, std::sync::atomic::Ordering::Release);
        }
    }

    /// Withdraw the first wake incident into the original terminal off-lease.
    ///
    /// # Errors
    /// Returns the original observer panic after effect acknowledgement.
    pub fn take_wake_incident(&self) -> std::thread::Result<()> {
        self.0
            .wake_incident
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .map_or(Ok(()), Err)
    }

    /// Whether the original target has completed its effect and retirement.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.0.settled.load(std::sync::atomic::Ordering::Acquire) == 2
    }

    /// Release Port DOWN only after the original process fanout is committed.
    pub fn release_downs(&self) {
        self.0
            .released
            .store(true, std::sync::atomic::Ordering::Release);
        let target = self
            .0
            .target_notify
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(target) = target {
            target.notify_one();
        }
    }

    /// Whether process death publication has preceded this Port DOWN.
    #[must_use]
    pub fn downs_released(&self) -> bool {
        self.0.released.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// A pending `port` monitor DOWN queued when a monitored port terminates,
/// drained by the scheduler and delivered to `observer` as
/// `{'DOWN', mref, port, object, reason}`.
#[derive(Debug, Clone)]
pub struct PortMonitorDown {
    /// The monitoring process to notify.
    pub observer: DreamPid,
    /// The monitor reference (the DOWN's `Ref`).
    pub mref: DreamRef,
    /// The DOWN object (port handle, or `{Name, Node}` for a by-name monitor).
    pub object: PortDownObject,

    /// Immutable reason retained independently of the exiting owner's heap.
    pub reason: OwnedTerm,
    /// Original owner-death publication fence, absent for ordinary close.
    pub owner_exit_receipt: Option<PortOwnerExitReceipt>,
}

impl PortMonitorDown {
    /// Retire one committed DOWN source after its destination publication.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if retiring the retained reason panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self)))
    }
}

/// The original close's detached monitor suffix and original FIFO seats.
/// This token never grants notification publication to a different table.
#[doc(hidden)]
#[must_use = "retained DOWNs must restore to their original queue or retire offloan"]
pub struct PreparedPortTraceMonitorDownRetention {
    credits: Arc<AtomicUsize>,
    prepared_count: usize,
    reserved_count: usize,
    downs: Vec<PortMonitorDown>,
}

impl PreparedPortTraceMonitorDownRetention {
    fn release_credit(&mut self) {
        let reserved = std::mem::take(&mut self.reserved_count);
        if reserved != 0 {
            let previous = self.credits.fetch_sub(reserved, Ordering::AcqRel);
            assert!(
                previous >= reserved,
                "original DOWN queue credit is consumed once"
            );
        }
    }

    /// Qualify the same original owner-exit completion on the retained suffix.
    pub fn fence_owner_exit(&mut self, receipt: &PortOwnerExitReceipt) {
        for down in &mut self.downs {
            down.owner_exit_receipt = Some(receipt.clone());
        }
    }

    /// Retire every original source independently after all table loans.
    ///
    /// # Errors
    /// Returns the first incident after attempting every source retirement.
    pub fn retire(mut self) -> std::thread::Result<()> {
        self.release_credit();
        let mut first = None;
        for down in self.downs.drain(..) {
            if let Err(incident) = down.retire() {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(secondary) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(secondary);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

impl Drop for PreparedPortTraceMonitorDownRetention {
    fn drop(&mut self) {
        self.release_credit();
    }
}

type RetainedPortMonitorReason = OwnedTerm;

type RetainedPortData = OwnedTerm;

/// Selected result of replacing one live port's opaque data owner.
#[doc(hidden)]
#[must_use = "the displaced selected port-data owner must retire under containment"]
pub struct SelectedPortDataUpdate {
    previous: Option<OwnedTerm>,
}

impl SelectedPortDataUpdate {
    /// Retire the displaced immutable owner outside port-table authority.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if the displaced owner's drop panics.
    pub fn retire(self) -> std::thread::Result<()> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.previous)))
    }
}

/// Selected outcome of one opaque port-data write attempt.
#[doc(hidden)]
#[must_use = "the exact selected port-data source must remain owned"]
pub enum SelectedPortDataSet {
    /// The local port is already absent; no table mutation occurred.
    Missing(OwnedTerm),
    /// The new owner is installed and the displaced owner must retire.
    Stored(SelectedPortDataUpdate),
}

/// Selected snapshot of one live port's opaque data slot.
#[doc(hidden)]
pub enum SelectedPortDataSnapshot {
    /// No value was installed, so the caller builds scalar `undefined`.
    Undefined,
    /// Exact immutable value retained independently of the table borrow.
    Value(OwnedTerm),
}

/// Borrowing selected view of queued port-monitor DOWN sources.
///
/// Reading the front does not withdraw it. The scheduler first reserves the
/// observer route and destination recipe, then commits exactly that front.
/// Dropping the guard before commit leaves the full queue untouched.
#[doc(hidden)]
pub struct GuardedPortMonitorDowns<'table> {
    pending: &'table mut VecDeque<PortMonitorDown>,
}

/// One selected host-owned port delivery awaiting destination publication.
#[doc(hidden)]
#[must_use = "a committed port-delivery source must retire under containment"]
#[allow(
    clippy::large_enum_variant,
    reason = "completed accept work enters its reserved FIFO without a later allocation"
)]
enum SelectedPortDeliveryEntry {
    Driver(SelectedPortDelivery),
    AsyncAccept(PreparedClassicAsyncAcceptWork),
    AsyncIo(PendingClassicAsyncIo),
}
impl SelectedPortDeliveryEntry {
    fn driver(&self) -> Option<&SelectedPortDelivery> {
        match self {
            Self::Driver(value) => Some(value),
            Self::AsyncAccept(_) | Self::AsyncIo(_) => None,
        }
    }
    fn driver_mut(&mut self) -> Option<&mut SelectedPortDelivery> {
        match self {
            Self::Driver(value) => Some(value),
            Self::AsyncAccept(_) | Self::AsyncIo(_) => None,
        }
    }
}

/// One prepared driver message retained by the original Port delivery FIFO.
pub struct SelectedPortDelivery {
    port: DreamPort,
    owner: DreamPid,
    binary_mode: bool,
    owner_linked: bool,
    message: PortMessage,
}

impl SelectedPortDelivery {
    /// Borrow the exact destination and host payload before commit.
    #[must_use]
    pub fn parts(&self) -> (&DreamPort, &DreamPid, bool, bool, &PortMessage) {
        (
            &self.port,
            &self.owner,
            self.binary_mode,
            self.owner_linked,
            self.message.delivery_message(),
        )
    }

    /// Observe original read progress without withdrawing its FIFO source.
    #[doc(hidden)]
    pub fn is_read_episode(&self) -> bool {
        matches!(self.message, PortMessage::ReadEpisode(_))
    }

    /// Transfer the earlier original reader observer incident once.
    #[doc(hidden)]
    pub fn take_read_incident(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        match &mut self.message {
            PortMessage::ReadEpisode(episode) => episode.take_incident(),
            _ => None,
        }
    }

    /// Advance only after the current output's destination accepted it.
    #[doc(hidden)]
    pub fn advance_read_episode(&mut self) -> bool {
        if let PortMessage::ReadEpisode(episode) = &mut self.message {
            episode.advance()
        } else {
            false
        }
    }

    /// Retire completed callback sources offloan, then permit original rearm.
    #[doc(hidden)]
    pub fn retire_completed(self) -> std::thread::Result<()> {
        if let PortMessage::ReadEpisode(episode) = self.message {
            episode.retire(true)
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.message)))
        }
    }

    /// Consume the exact source after destination publication is prepared.
    pub fn into_parts(self) -> (DreamPort, DreamPid, bool, bool, PortMessage) {
        (
            self.port,
            self.owner,
            self.binary_mode,
            self.owner_linked,
            self.message,
        )
    }

    /// Retire one committed host delivery after destination publication.
    ///
    /// # Errors
    ///
    /// Returns a contained panic payload if the retained host source panics
    /// during retirement.
    pub fn retire(self) -> std::thread::Result<()> {
        if let PortMessage::ReadEpisode(episode) = self.message {
            episode.retire(false)
        } else {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.message)))
        }
    }
}

/// Borrowing selected view of the table-owned host-delivery FIFO.
///
/// The table moves newly observed driver sources into this durable queue only
/// after reserving their exact capacity. Dropping the guard leaves every
/// uncommitted source in this same queue and order for the next scheduler
/// attempt; it does not try to push host messages back through their receiver.
#[doc(hidden)]
pub struct GuardedPortDeliveries<'table> {
    table: &'table mut PortTable,
}

/// One selected busy-port FIFO entry with its immutable delivery set.
///
/// The scheduler freezes OTP-ordered recipients at the first attempt and
/// advances the front's cursor only after each recipient publication. Dropping
/// the guard leaves both source and progress installed for retry.
struct SelectedBusyPortSuspend {
    source: (DreamPid, DreamPort),
    recipients: Option<Vec<DreamPid>>,
    delivered: usize,
}

/// Borrowing selected view of rootless busy-port suspend events.
#[doc(hidden)]
pub struct GuardedBusyPortSuspends<'table> {
    pending: &'table mut VecDeque<SelectedBusyPortSuspend>,
}

impl GuardedBusyPortSuspends<'_> {
    /// Inspect the exact FIFO front without withdrawing either identity.
    #[must_use]
    pub fn front(&self) -> Option<&(DreamPid, DreamPort)> {
        self.pending.front().map(|front| &front.source)
    }

    /// Whether the front has an immutable recipient snapshot.
    #[must_use]
    pub fn front_recipients_frozen(&self) -> bool {
        self.pending
            .front()
            .is_some_and(|front| front.recipients.is_some())
    }

    /// Freeze the complete ordered recipient set before the first send.
    ///
    /// The caller reserves and fills `recipients` before this mutation. A
    /// retry keeps the same set even if monitor configuration changes later.
    ///
    /// # Panics
    ///
    /// Panics if no FIFO front exists or its recipient set was already frozen.
    pub fn freeze_front_recipients(&mut self, recipients: Vec<DreamPid>) {
        let front = self.pending.front_mut().expect("a busy-port front exists");
        assert!(
            front.recipients.is_none(),
            "busy-port recipients freeze once"
        );
        front.recipients = Some(recipients);
    }

    /// Next recipient whose publication has not completed.
    #[must_use]
    pub fn next_front_recipient(&self) -> Option<&DreamPid> {
        let front = self.pending.front()?;
        front.recipients.as_ref()?.get(front.delivered)
    }

    /// Advance exactly once after the next recipient's publication settles.
    ///
    /// # Panics
    ///
    /// Panics if the front is absent, recipients are not frozen, or every
    /// frozen recipient was already marked delivered.
    pub fn mark_front_recipient_delivered(&mut self) {
        let front = self.pending.front_mut().expect("a busy-port front exists");
        let count = front
            .recipients
            .as_ref()
            .expect("busy-port recipients are frozen")
            .len();
        assert!(front.delivered < count, "a busy-port recipient is pending");
        front.delivered += 1;
    }

    /// Whether every frozen recipient has settled.
    #[must_use]
    pub fn front_complete(&self) -> bool {
        self.pending.front().is_some_and(|front| {
            front
                .recipients
                .as_ref()
                .is_some_and(|recipients| front.delivered == recipients.len())
        })
    }

    /// Commit one front only after every frozen recipient has settled.
    #[must_use]
    pub fn commit_front(&mut self) -> Option<(DreamPid, DreamPort)> {
        if !self.front_complete() {
            return None;
        }
        self.pending.pop_front().map(|front| front.source)
    }

    /// Whether no selected busy-port event remains installed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

impl GuardedPortDeliveries<'_> {
    /// Inspect the exact FIFO front without withdrawing its bytes or identity.
    #[must_use]
    pub fn front(&self) -> Option<&SelectedPortDelivery> {
        self.table
            .pending_port_deliveries
            .front()
            .and_then(SelectedPortDeliveryEntry::driver)
    }

    /// Commit the exact front after its destination publication is prepared.
    #[must_use = "the committed source must retire under containment"]
    pub fn commit_front(&mut self) -> Option<SelectedPortDelivery> {
        self.table.take_selected_port_delivery_front()
    }

    /// Commit one natural-exit front and remove its terminated port.
    ///
    /// Monitor-DOWN capacity is reserved while the exact exit marker remains
    /// installed. The retained table borrow then makes the front pop and port
    /// removal one allocation-free commit.
    ///
    /// # Errors
    ///
    /// Rejects a foreign port identity or refused monitor-DOWN capacity,
    /// leaving the exit front installed for retry.
    ///
    /// # Panics
    ///
    /// Panics if the checked exit front disappears despite the retained
    /// exclusive table borrow, violating the queue invariant.
    pub fn commit_natural_exit_front(
        &mut self,
    ) -> Result<Option<(SelectedPortDelivery, SelectedPortRemoval)>, PortIdentityError> {
        let Some(front) = self.table.selected_port_delivery_front() else {
            return Ok(None);
        };
        if !matches!(
            front.message,
            PortMessage::Exit | PortMessage::DriverExit(_)
        ) {
            return Ok(None);
        }
        let port = front.port.clone();
        let reason = match front.message {
            PortMessage::DriverExit(reason) => {
                OwnedTerm::portable_atom(erly_symbols::Atom::known(reason))
            }
            _ => normal_owned_down_reason(),
        };
        let removal = self.table.remove_port_with_reason(&port, &reason)?;
        let delivery = self
            .table
            .take_selected_port_delivery_front()
            .expect("one prepared natural-exit front remains installed");
        Ok(Some((delivery, removal)))
    }

    /// Whether no staged host-owned delivery remains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.table.pending_port_deliveries.is_empty()
    }
}

impl GuardedPortMonitorDowns<'_> {
    /// Borrow the FIFO front only after its original process death is published.
    #[must_use]
    pub fn publishable_front(&self) -> Option<&PortMonitorDown> {
        self.front().filter(|down| {
            down.owner_exit_receipt
                .as_ref()
                .is_none_or(PortOwnerExitReceipt::downs_released)
        })
    }

    /// Inspect the exact FIFO front without withdrawing its owned reason.
    #[must_use]
    pub fn front(&self) -> Option<&PortMonitorDown> {
        self.pending.front()
    }

    /// Commit the exact front after its destination publication is prepared.
    #[must_use = "the committed source must retire under containment"]
    pub fn commit_front(&mut self) -> Option<PortMonitorDown> {
        self.pending.pop_front()
    }

    /// Whether no pending monitor notification remains.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// One process's monitor of a port: the target half of an
/// `erlang:monitor(port, PortOrName)`, stored in the `PortTable`'s
/// `monitored_by` set under the port's numeric id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortMonitor {
    /// The monitor reference issued at `monitor/2` time (the DOWN's `Ref`).
    pub mref: DreamRef,
    /// The monitoring process (an entry of `port_info(monitored_by)`; the DOWN
    /// recipient).
    pub observer: DreamPid,
    /// `Some(Name)` when the monitor was created by a registered port name: the
    /// DOWN object is then `{Name, node()}` rather than the port handle
    /// (mirroring a by-name process monitor). The node is always the local node,
    /// supplied when the DOWN term is built. `None` for a by-handle monitor.
    pub name: Option<AtomIndex>,
}

/// A plain-data snapshot of one open port for the crash dump.
///
/// Mirrors the fields OTP's `dump_port` writes to a `=port:<Id>` block that
/// DREAM can report: the port id, its table slot, the connected (owner) pid,
/// the driver / program name it controls, its binary mode, and the I/O byte
/// counters. Identity fields are pre-formatted to their display strings so the
/// consumer (`dreamvm-logging`) need not depend on the port term types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortSnapshot {
    /// The port id in BEAM display form, `#Port<node.id>`.
    pub id: String,
    /// The port's numeric id (DREAM's port-table key; the analogue of OTP's
    /// `internal_port_index` "Slot").
    pub slot: u64,
    /// The owning process pid, display form `<n.n.n>` (OTP "Connected").
    pub connected_pid: String,
    /// The driver / program name the port controls (OTP
    /// `Port controls <desc>: <name>`).
    pub name: String,
    /// Whether the port delivers binary payloads (erly `BINARY_IO`).
    pub binary_mode: bool,
    /// Bytes delivered up to Erlang (OTP "Input"); `None` for driver ports that
    /// keep no byte counter.
    pub input_bytes: Option<u64>,
    /// Bytes written to the port (OTP "Output"); `None` for counter-less ports.
    pub output_bytes: Option<u64>,
    /// Bytes queued but not yet flushed (OTP "Queue"); `None` when not tracked.
    pub queue_bytes: Option<u64>,
}

impl PortTable {
    /// The default port limit: matches OTP's `sys_max_files()` baseline on
    /// Linux with `ulimit -n = 524288`.
    ///
    /// OTP source: `ERTS_DEFAULT_MAX_PORTS` (`1<<16 = 65536`), raised to
    /// `sys_max_files()` in `erts_init_io` when no `+Q` flag is given.
    ///
    /// OTP probe (29.0.5, `ulimit -n` = 524288):
    ///   `erlang:system_info(port_limit)` -> `524288`.
    pub const DEFAULT_MAX_PORTS: u32 = 524_288;

    /// Create an empty port table in the owning VM's identity domain.
    pub fn new(identity_domain: VmIdentityDomain) -> Self {
        Self::with_vm_resources(
            Arc::new(IoAccounting::new()),
            Arc::new(EnvStore::from_host()),
            identity_domain,
        )
    }

    /// Create an empty port table with its owning VM's resource handles.
    pub fn with_vm_resources(
        io_accounting: Arc<IoAccounting>,
        environment: Arc<EnvStore>,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self::with_vm_resources_and_id_generator(
            io_accounting,
            environment,
            PortIdGenerator::new(),
            identity_domain,
        )
    }

    /// Create an empty port table using a VM's shared identity and port-ID sequence.
    pub fn with_vm_resources_and_id_generator(
        io_accounting: Arc<IoAccounting>,
        environment: Arc<EnvStore>,
        id_gen: PortIdGenerator,
        identity_domain: VmIdentityDomain,
    ) -> Self {
        Self::with_vm_resources_and_id_generator_on_home(
            io_accounting,
            environment,
            id_gen,
            identity_domain,
            0,
        )
    }

    /// Construct the original table on its configured scheduler home.
    /// Standalone table constructors use home zero. A topology supplies the
    /// actual zero-based home before any reservation or host effect exists.
    #[doc(hidden)]
    pub fn with_vm_resources_and_id_generator_on_home(
        io_accounting: Arc<IoAccounting>,
        environment: Arc<EnvStore>,
        id_gen: PortIdGenerator,
        identity_domain: VmIdentityDomain,
        home: usize,
    ) -> Self {
        let data_notify = Arc::new(Notify::new());
        let membership: Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership> =
            Arc::new(id_gen.clone());
        Self {
            home,
            identity_domain,
            environment,
            io_accounting,
            ports: HashMap::new(),
            open_slot_credits: Arc::new(std::array::from_fn(|_| AtomicUsize::new(0))),
            ip_tracers: HashMap::new(),
            ram_files: HashMap::new(),

            inet_drivers: HashMap::new(),
            classic_ports: HashMap::new(),
            installed_classic_accepts: 0,
            installed_classic_io: 0,

            profile_activity: crate::profile_activity::PortProfileJournal::new(Arc::clone(
                &data_notify,
            )),
            port_data: HashMap::new(),
            membership,
            id_gen,
            pending_messages: Arc::new(AtomicUsize::new(0)),
            data_notify,

            busy_suspends: VecDeque::new(),
            monitored_by: HashMap::new(),
            pending_monitor_downs: VecDeque::new(),
            pending_monitor_down_credits: Arc::new(AtomicUsize::new(0)),

            pending_port_deliveries: VecDeque::new(),
            pending_port_delivery_credits: Arc::new(AtomicUsize::new(0)),
            #[cfg(any(test, feature = "fault-inject"))]
            fail_next_monitor_down_reservation: false,
            #[cfg(any(test, feature = "fault-inject"))]
            fail_next_linked_backing_preparation: false,
            #[cfg(test)]
            fail_next_shutdown_port_close: false,
            #[cfg(test)]
            fail_next_port_delivery_reservation: false,
            #[cfg(test)]
            fail_next_port_data_reservation: false,
            #[cfg(test)]
            fail_next_port_monitor_reservation: false,
            #[cfg(test)]
            fail_next_port_slot_reservation: false,
            #[cfg(test)]
            fail_next_busy_suspend_reservation: false,
            #[cfg(test)]
            fail_next_owner_unlink_reservation: false,
        }
    }

    /// Return the VM identity shared with this table's runtime siblings.
    #[doc(hidden)]
    #[must_use]
    pub fn identity_domain(&self) -> &VmIdentityDomain {
        &self.identity_domain
    }

    /// Refuse one linked setup backing preparation after the host effect.
    #[cfg(any(test, feature = "fault-inject"))]
    #[doc(hidden)]
    pub fn fail_next_linked_backing_preparation_for_test(&mut self) {
        self.fail_next_linked_backing_preparation = true;
    }

    /// Reject the next selected monitor-DOWN reserve before close mutation.
    #[cfg(any(test, feature = "fault-inject"))]
    #[doc(hidden)]
    pub fn fail_next_monitor_down_reservation_for_test(&mut self) {
        self.fail_next_monitor_down_reservation = true;
    }

    /// Observe whether the original injected DOWN reservation refusal is unspent.
    #[cfg(feature = "fault-inject")]
    #[doc(hidden)]
    #[must_use]
    pub fn monitor_down_reservation_failure_pending_for_test(&self) -> bool {
        self.fail_next_monitor_down_reservation
    }

    /// Panic after the next prepared OS port arms descriptor closure.
    #[cfg(test)]
    fn fail_next_shutdown_port_close_for_test(&mut self) {
        self.fail_next_shutdown_port_close = true;
    }

    /// Reserve one original classic controlling-process graph replacement.
    ///
    /// # Errors
    /// Returns exact identity or storage refusal before any owner effect.
    ///
    /// # Panics
    /// Panics if the admitted one-element seat loses its exact length.
    #[doc(hidden)]
    pub fn prepare_classic_owner_link_transfer(
        &self,
        port: &DreamPort,
        old_owner: &DreamPid,
        new_owner: &DreamPid,
    ) -> Result<
        Box<dyn dreamvm_resources::inet_control::SelectedInetOwnerLinkTransfer>,
        PortIdentityError,
    > {
        let id = self.require_local_port(port)?;
        self.require_local_pid(old_owner)?;
        self.require_local_pid(new_owner)?;
        let mut seat = Vec::new();
        seat.try_reserve_exact(1)
            .map_err(|_| PortIdentityError::Storage)?;
        if seat.capacity() != 1 {
            return Err(PortIdentityError::Storage);
        }
        let link = self
            .id_gen
            .prepare_selected_port_link(id, port, new_owner)?;
        seat.push(crate::port_id::PreparedClassicOwnerLink {
            link,
            old_owner: old_owner.clone(),
        });
        let seat: Box<[crate::port_id::PreparedClassicOwnerLink; 1]> = seat
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("one admitted owner-link seat"));
        Ok(seat)
    }

    fn require_local_pid(&self, pid: &DreamPid) -> Result<(), PortIdentityError> {
        pid.local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalPid)?;
        Ok(())
    }

    fn require_local_port(&self, port: &DreamPort) -> Result<u64, PortIdentityError> {
        port.local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalPort)
    }

    fn require_local_ref(&self, reference: &DreamRef) -> Result<(), PortIdentityError> {
        reference
            .local_parts(&self.identity_domain)
            .ok_or(PortIdentityError::NonLocalRef)?;
        Ok(())
    }

    fn invalid_owner(error: PortIdentityError) -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, error)
    }

    /// Clone the node-wide port-ID sequence used by this table.
    pub fn id_generator(&self) -> PortIdGenerator {
        self.id_gen.clone()
    }

    /// Borrow the selected busy-port event FIFO for prepared publication.
    #[doc(hidden)]
    pub fn guard_busy_suspends(&mut self) -> GuardedBusyPortSuspends<'_> {
        GuardedBusyPortSuspends {
            pending: &mut self.busy_suspends,
        }
    }

    /// The configured port limit (reported by `system_info(port_limit)`).
    pub fn max_ports(&self) -> u32 {
        self.id_gen.selected_max_ports()
    }

    /// Snapshot every occupied port slot for the crash dump (`=port:<Id>`).
    ///
    /// Covers all port kinds:
    /// - OS spawn / `fd` ports (`self.ports`): full fidelity: owner, program
    ///   name, binary mode, and the live `Input`/`Output`/`Queue` byte
    ///   counters.
    /// - In-VM `ram_file_drv` ports (`self.ram_files`): id + owner + the
    ///   `ram_file_drv` driver name. These hold an in-memory buffer, not a
    ///   host stream, so they keep no `Input`/`Output`/`Queue` byte counters;
    ///   those fields are `None` rather than a fabricated zero.
    ///
    /// - IP-tracer ports (`self.ip_tracers`): id + owner + driver name. They
    ///   retain the owner assigned by `open_port/2`, just like OTP driver ports.
    ///
    /// Read-only over the in-memory maps; safe to call from the fault path.
    pub fn port_snapshot(&self) -> Vec<PortSnapshot> {
        use std::sync::atomic::Ordering::Relaxed;

        let mut out = Vec::with_capacity(self.occupied_slots());

        for (slot, port) in &self.ports {
            out.push(PortSnapshot {
                id: port.id.to_string(),
                slot: *slot,
                connected_pid: port.owner_pid.to_string(),
                name: port.name.clone(),
                binary_mode: port.binary_mode,
                input_bytes: Some(port.bytes_in.load(Relaxed)),
                output_bytes: Some(port.bytes_out.load(Relaxed)),
                queue_bytes: Some(port.out_queue_bytes.load(Relaxed)),
            });
        }

        for (slot, (ram, id, owner)) in &self.ram_files {
            out.push(PortSnapshot {
                id: id.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                // OTP: `ram_file_drv` is a linked-in driver; the port controls
                // that driver, not an external process.
                name: ram.name.clone(),
                // ram_file replies are byte lists or binaries per the caller's
                // open mode; the port itself has no fixed binary flag, so it is
                // reported as a non-binary linked-in driver port.
                binary_mode: false,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        for (slot, seat) in &self.classic_ports {
            let ClassicPortSeat::Live { port, resource, .. } = seat else {
                continue;
            };
            let Some(owner) = resource.owner() else {
                continue;
            };
            let Some((name, binary_mode)) = resource.driver_metadata() else {
                continue;
            };
            out.push(PortSnapshot {
                id: port.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                name: name.to_owned(),
                binary_mode,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        for (slot, (driver, id, owner, ..)) in &self.inet_drivers {
            out.push(PortSnapshot {
                id: id.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                name: driver.name().to_owned(),
                binary_mode: driver.binary_mode(),
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        for (slot, (_tracer, id, owner, name)) in &self.ip_tracers {
            out.push(PortSnapshot {
                id: id.to_string(),
                slot: *slot,
                connected_pid: owner.to_string(),
                name: name.clone(),
                binary_mode: true,
                input_bytes: None,
                output_bytes: None,
                queue_bytes: None,
            });
        }

        out
    }

    /// Set the maximum port count (from `+Q` / `configure_vm_flags`).
    ///
    /// Existing ports and admitted reservations survive a lower limit.
    /// The next admission observes the new ceiling across all scheduler homes.
    pub fn set_max_ports(&mut self, limit: u32) {
        self.id_gen.set_selected_max_ports(limit);
    }

    /// Total number of ports occupying a slot in the table: OS spawn ports plus
    /// IP-tracer ports. Both share the `PortIdGenerator` and both count against
    /// `max_ports`, mirroring OTP's single `erts_port` table that holds spawn
    /// drivers and the IP tracer alike.
    fn occupied_slots(&self) -> usize {
        let occupied = self.ports.len() + self.ram_files.len() + self.ip_tracers.len();

        occupied
            + self.inet_drivers.len()
            + self
                .classic_ports
                .values()
                .filter(|seat| matches!(seat, ClassicPortSeat::Live { .. }))
                .count()
    }

    /// `true` when a new port would exceed the configured `+Q` limit.
    ///
    /// The BEAM-facing open path (`ops::open_port`) consults this before
    /// spawning the OS child / binding the tracer listener and raises
    /// `error:system_limit` when it returns `true`.
    ///
    /// OTP: a full port table makes `create_port` return NULL, and
    /// `erts_open_driver` returns `SYSTEM_LIMIT`.
    pub fn at_port_limit(&self) -> bool {
        self.id_gen.selected_at_port_limit()
    }

    fn reserve_selected_port_slot(
        &mut self,
        kind: SelectedPortSlotKind,
    ) -> Result<(), PortIdentityError> {
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_slot_reservation) {
            return Err(PortIdentityError::Storage);
        }
        let additional = self.open_slot_credits[kind as usize]
            .load(Ordering::Acquire)
            .checked_add(1)
            .ok_or(PortIdentityError::Storage)?;
        let reserved = match kind {
            SelectedPortSlotKind::Os => self.ports.try_reserve(additional),
            SelectedPortSlotKind::Ram => self.ram_files.try_reserve(additional),
            SelectedPortSlotKind::Inet => self.inet_drivers.try_reserve(additional),
            SelectedPortSlotKind::Tracer => self.ip_tracers.try_reserve(additional),
        };
        reserved.map_err(|_| PortIdentityError::Storage)
    }

    /// Reserve one actual classic socket row before any host effect.
    /// Pending rows consume capacity and the existing VM port reservation,
    /// but do not enter live port membership.
    ///
    /// # Errors
    /// Returns a typed identity or storage refusal before inserting a row.
    #[doc(hidden)]
    pub fn prepare_classic_port_admission(
        &mut self,
        owner: DreamPid,
        monitors: Arc<dreamvm_bif_inet::InetMonitorRegistry>,
        deliveries: Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>,
    ) -> Result<PreparedClassicPortAdmission, crate::ResidentPortOpenError> {
        if owner.local_parts(monitors.identity_domain()).is_none()
            || !deliveries.accepts_owner(&owner)
        {
            return Err(crate::ResidentPortOpenError::Badarg);
        }
        self.require_local_pid(&owner)
            .map_err(|_| crate::ResidentPortOpenError::Badarg)?;
        self.classic_ports
            .try_reserve(1)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_data_reservation) {
            return Err(crate::ResidentPortOpenError::SystemLimit);
        }
        self.port_data
            .try_reserve(1)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let live_reservation = self.id_gen.reserve_selected_port_live(self.home)?;
        let port = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let key = port
            .local_parts(&self.identity_domain)
            .ok_or(crate::ResidentPortOpenError::Badarg)?;
        let activity_source = dreamvm_resources::port_profile::PortActivitySource::new(
            port.clone(),
            Arc::clone(&self.profile_activity),
        );
        let birth_activity = activity_source
            .reserve()
            .map_err(|()| crate::ResidentPortOpenError::SystemLimit)?;
        // An actual hidden row conserves this capacity across overlapping
        // detached admissions and ordinary live port-data writes.
        self.port_data.insert(
            key,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("undefined")),
        );
        self.classic_ports.insert(
            key,
            ClassicPortSeat::Pending {
                port: port.clone(),
                owner: owner.clone(),
            },
        );
        Ok(PreparedClassicPortAdmission {
            accepts: Some(ClassicPortOperations::default()),
            activity_source,
            birth_activity,
            table_identity: Arc::clone(&self.data_notify),
            key,
            port,
            owner,
            live_reservation: Some(live_reservation),
            staged_resource: None,
            staged_backend_data: None,
            retired_backend_data: None,
            membership: Arc::clone(&self.membership),
            monitors,
            deliveries,
        })
    }

    fn classic_admission_key(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<u64, PortIdentityError> {
        if !Arc::ptr_eq(&self.data_notify, &admission.table_identity) {
            return Err(PortIdentityError::NonLocalPort);
        }
        self.require_local_port(&admission.port)?;
        self.original_classic_admission_key(admission)
    }

    // Original cancellation remains valid after runtime identity sealing.
    // This private key is qualified by the issuing table and exact pending row.
    fn original_classic_admission_key(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<u64, PortIdentityError> {
        if !Arc::ptr_eq(&self.data_notify, &admission.table_identity) {
            return Err(PortIdentityError::NonLocalPort);
        }
        let key = admission.key;
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Pending { port, owner })
                if port == &admission.port && owner == &admission.owner =>
            {
                Ok(key)
            }
            _ => Err(PortIdentityError::NonLocalPort),
        }
    }

    /// Qualify and stage the same dormant backing before publication loans.
    /// Retrying the same resource preserves this original admission owner.
    ///
    /// # Errors
    /// Returns typed refusal without consuming the token or original resource.
    #[doc(hidden)]
    pub fn prepare_classic_port_resource(
        &self,
        admission: &mut PreparedClassicPortAdmission,
        resource: &dreamvm_term::ResourceRef,
        route: &dreamvm_bif_inet::ClassicBirthRegistry,
        backend_override: Option<dreamvm_bif_inet::ClassicTcpFamily>,
    ) -> Result<(), PortIdentityError> {
        self.classic_admission_key(admission)?;
        if let Some(staged) = &admission.staged_resource {
            return if staged.as_resource_ref().ptr_eq(resource) {
                Ok(())
            } else {
                Err(PortIdentityError::NonLocalPort)
            };
        }
        let classic = dreamvm_bif_inet::ClassicPortResource::from_resource_ref(
            resource,
            route.clone(),
            admission.port.clone(),
            admission.identity_domain().clone(),
            Arc::clone(&admission.membership),
            Arc::clone(&admission.monitors),
            Arc::clone(&admission.deliveries),
        )
        .ok_or(PortIdentityError::NonLocalPort)?;
        if classic.owner().as_ref() != Some(&admission.owner) {
            return Err(PortIdentityError::NonLocalPid);
        }
        if !classic
            .activity_source()
            .is_some_and(|source| source.same_source(&admission.activity_source))
        {
            return Err(PortIdentityError::NonLocalPort);
        }
        let backend = backend_override
            .map_or_else(
                || classic.backend_module(),
                |family| Some(family.backend_module()),
            )
            .ok_or(PortIdentityError::NonLocalPort)?;
        admission.staged_backend_data =
            Some(OwnedTerm::portable_atom(erly_symbols::Atom::known(backend)));
        admission.staged_resource = Some(classic);
        Ok(())
    }

    /// Publish the already qualified resource without borrowing its state.
    /// Original routes and callback token remain in the original admission
    /// for its existing guard-free retirement after this publication loan.
    ///
    /// # Errors
    /// Returns a typed refusal for a foreign or no longer pending admission.
    ///
    /// # Panics
    /// Panics when the owning caller omitted prepublication resource staging.
    #[doc(hidden)]
    pub fn commit_prepared_classic_port_admission(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
    ) -> Result<DreamPort, PortIdentityError> {
        self.commit_classic_port_admission_with_inheritance(admission, || {})
    }

    /// Publish original trace inheritance before the same classic Port is Live.
    /// The upper frame retains the original trace guard through this commit.
    ///
    /// # Errors
    /// Returns the original table qualification refusal before any mutation.
    #[doc(hidden)]
    pub fn commit_prepared_classic_port_admission_with_trace(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
        sessions: &mut dreamvm_trace::registry::SessionMap,
        birth: &mut dreamvm_trace::registry::PreparedSelectedPortTraceBirth,
    ) -> Result<DreamPort, PortIdentityError> {
        let domain = self.identity_domain.clone();
        self.commit_classic_port_admission_with_inheritance(admission, || {
            sessions.commit_selected_port_trace_birth(birth, &domain);
        })
    }

    fn commit_classic_port_admission_with_inheritance(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
        inherit: impl FnOnce(),
    ) -> Result<DreamPort, PortIdentityError> {
        let key = self.classic_admission_key(admission)?;
        assert!(
            admission.staged_resource.is_some(),
            "classic publication retains its staged resource"
        );
        assert!(
            admission.live_reservation.is_some(),
            "classic publication retains its exact live reservation"
        );
        // The same table row is already admitted and still unpublished.
        // Swapping retains the old scalar source for postlease retirement.
        let data_slot = self
            .port_data
            .get_mut(&key)
            .expect("classic admission retains its original port-data seat");
        let backend = admission
            .staged_backend_data
            .as_mut()
            .expect("classic publication retains its staged backend data");
        std::mem::swap(data_slot, backend);
        let resource = admission
            .staged_resource
            .take()
            .expect("validated staged classic resource");
        let live_reservation = admission
            .live_reservation
            .take()
            .expect("validated classic reservation");
        let port = admission.port.clone();
        self.classic_ports.insert(
            key,
            ClassicPortSeat::Live {
                port: port.clone(),
                resource,
                accepts: admission
                    .accepts
                    .take()
                    .expect("classic publication retains its admitted accept seat"),
            },
        );
        inherit();
        live_reservation.commit(key, &port, &admission.owner);
        Ok(port)
    }

    /// Prepare exact canonical classic output subscriptions for op24.
    /// Pending rows and other driver families do not match this operation.
    ///
    /// # Errors
    /// Foreign or dead identities refuse as badarg; capacity refusal preserves
    /// the original request without driver effects.
    #[doc(hidden)]
    pub fn prepare_classic_output_subscriptions(
        &self,
        port: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicOutputSubscriptions>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_output_subscriptions(caller, data)
                .map(Some)
                .map_err(|_| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Borrow the original canonical live index before any classic host effect.
    #[doc(hidden)]
    pub fn selected_port_membership(
        &self,
    ) -> Arc<dyn dreamvm_resources::port_membership::SelectedPortMembership> {
        Arc::clone(&self.membership)
    }

    /// Snapshot the complete original port link cohort for terminal fanout.
    #[doc(hidden)]
    pub fn linked_processes(&self, port: &DreamPort) -> Result<Vec<DreamPid>, PortIdentityError> {
        self.id_gen
            .selected_port_links(self.require_local_port(port)?)
    }

    /// Original table placement used while admitting a monitor origin.
    #[doc(hidden)]
    #[must_use]
    pub fn original_home(&self) -> usize {
        self.home
    }

    /// Route an exact committed Port to its original table across siblings.
    /// This lookup neither lends its row nor changes membership or ownership.
    #[doc(hidden)]
    pub fn selected_port_home(&self, port: &DreamPort) -> Result<Option<usize>, PortIdentityError> {
        self.require_local_port(port)?;
        Ok(self.id_gen.selected_port_home(port, &self.identity_domain))
    }

    /// Qualify a synchronous command attempt at this exact original Home.
    /// The canonical hint only blocks asynchronous callers. Busy OS commands
    /// remain on their existing queued path.
    #[doc(hidden)]
    #[must_use]
    pub fn permits_immediate_command(&self, port: &DreamPort, asynchronous: bool) -> bool {
        let Ok(id) = self.require_local_port(port) else {
            return false;
        };
        if !self.port_exists(id)
            || self.id_gen.selected_port_home(port, &self.identity_domain) != Some(self.home)
        {
            return false;
        }
        let Some(parallelism) = self.id_gen.selected_port_parallelism(id) else {
            return false;
        };
        if asynchronous && parallelism {
            return false;
        }
        !self
            .ports
            .get(&id)
            .is_some_and(|port| port.selected_busy_snapshot())
    }

    /// Route only an exact name transaction through the retained original
    /// Closing row. Other Port operations must use the Live-only locator.
    ///
    /// # Errors
    /// Returns the original foreign Port identity refusal.
    #[doc(hidden)]
    pub fn selected_port_name_home(
        &self,
        port: &DreamPort,
    ) -> Result<Option<usize>, PortIdentityError> {
        self.require_local_port(port)?;
        Ok(self
            .id_gen
            .selected_port_name_home(port, &self.identity_domain))
    }

    /// Qualify an admitted operation at its original table. A withdrawn Port
    /// retains ordinary missing-port terminal semantics; a Live sibling row
    /// cannot authorize an effect on this table.
    ///
    /// # Errors
    /// Returns the original foreign identity refusal without effects.
    #[doc(hidden)]
    pub fn accepts_original_port_home(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self
            .selected_port_home(port)?
            .is_none_or(|home| home == self.home))
    }

    /// Borrow a weak provider locator from an exact canonical live seat.
    /// Pending rows are never observable through this lookup.
    ///
    /// # Errors
    /// Returns a typed refusal for a foreign port identity.
    #[doc(hidden)]
    pub fn classic_port_locator(
        &self,
        port: &DreamPort,
    ) -> Result<Option<dreamvm_bif_inet::ClassicPortLocator>, PortIdentityError> {
        let key = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => {
                Some(resource.downgrade(current.clone(), self.identity_domain.clone()))
            }
            _ => None,
        })
    }

    /// Borrow the staged allocation's weak locator before scalar publication.
    ///
    /// # Errors
    /// Returns a typed refusal for an unqualified or unstaged admission.
    #[doc(hidden)]
    pub fn prepared_classic_port_locator(
        &self,
        admission: &PreparedClassicPortAdmission,
    ) -> Result<dreamvm_bif_inet::ClassicPortLocator, PortIdentityError> {
        self.classic_admission_key(admission)?;
        let resource = admission
            .staged_resource
            .as_ref()
            .ok_or(PortIdentityError::NonLocalPort)?;
        Ok(resource.downgrade(admission.port.clone(), self.identity_domain.clone()))
    }

    /// Remove only the original unpublished seat at its owning scheduler.
    /// Staged host backing and captured routes stay in the original token
    /// for its existing postlease retirement, rather than dropping here.
    ///
    /// # Errors
    /// Returns a typed refusal without changing a foreign or stale token.
    #[doc(hidden)]
    pub fn rollback_classic_port_admission(
        &mut self,
        admission: &mut PreparedClassicPortAdmission,
    ) -> Result<(), PortIdentityError> {
        let key = self.original_classic_admission_key(admission)?;
        assert!(
            admission.retired_backend_data.is_none(),
            "one original pending data seat retires once"
        );
        admission.retired_backend_data = self.port_data.remove(&key);
        self.classic_ports.remove(&key);
        drop(admission.live_reservation.take());
        Ok(())
    }

    /// Reserve the exact table slot and mint the identity for one selected
    /// lexical open without making any port live.
    ///
    /// The returned guard keeps the table borrowed. Its identity can therefore
    /// be installed into a private process destination before
    /// [`PreparedPortOpenIdentity::prepare_host`] starts a child, wraps a
    /// descriptor, binds a listener, or constructs an in-VM driver.
    #[doc(hidden)]
    pub fn prepare_selected_port_open(
        &mut self,
        target: crate::ResidentPortOpen,
        owner: DreamPid,
    ) -> Result<PreparedPortOpenIdentity<'_>, crate::ResidentPortOpenError> {
        if self.at_port_limit() {
            return Err(crate::ResidentPortOpenError::SystemLimit);
        }
        self.require_local_pid(&owner)
            .map_err(|_| crate::ResidentPortOpenError::Badarg)?;
        let kind = match &target {
            crate::ResidentPortOpen::Spawn(_)
            | crate::ResidentPortOpen::FileDescriptor { .. }
            | crate::ResidentPortOpen::FileTracer { .. } => SelectedPortSlotKind::Os,
            crate::ResidentPortOpen::RamFile { .. } => SelectedPortSlotKind::Ram,
            crate::ResidentPortOpen::InetDriver { .. } => SelectedPortSlotKind::Inet,
            crate::ResidentPortOpen::IpTracer { .. } => SelectedPortSlotKind::Tracer,
        };
        self.reserve_selected_port_slot(kind)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?;
        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| crate::ResidentPortOpenError::SystemLimit)?
            .with_parallelism(target.parallelism());
        let port = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        Ok(PreparedPortOpenIdentity {
            table: self,
            port,
            owner,
            target,
            live_reservation,
            slot_credit: None,
        })
    }

    /// Return the shared port-data wakeup notify.
    ///
    /// The scheduler awaits this (with a timeout) when it parks with an empty
    /// run queue but open ports are present, so port data wakes the scheduler
    /// immediately rather than waiting for the next 1 ms poll tick.
    pub fn data_notify(&self) -> &Arc<Notify> {
        &self.data_notify
    }

    fn prepare_classic_accept_close_sources(
        &self,
        key: u64,
    ) -> Result<Vec<ClassicAsyncAcceptState>, PortIdentityError> {
        let mut sources = Vec::new();
        if let Some(ClassicPortSeat::Live { accepts, .. }) = self.classic_ports.get(&key) {
            sources
                .try_reserve_exact(accepts.operations.len())
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(sources)
    }

    // OTP tcp_close_check replies closed only to still-pending accepts. Already
    // completed delivery sources keep their original result and FIFO position.
    fn close_classic_accept_operations(
        &mut self,
        listener: &DreamPort,
        accepts: &mut ClassicPortOperations,
        sources: &mut Vec<ClassicAsyncAcceptState>,
    ) {
        accepts.retired_io = self.close_linked_async_io(accepts.io.pop());
        let mut index = 0;
        while index < accepts.operations.len() {
            if !accepts.operations[index].caller_is_live() {
                accepts.operations[index]
                    .rollback(self)
                    .expect("closing caller cancels original child");
                index += 1;
                continue;
            }
            let mut operation = accepts.operations.remove(index);
            if matches!(&operation.state, ClassicAsyncAcceptState::Pending(_)) {
                assert!(
                    sources.len() < sources.capacity(),
                    "original close source capacity"
                );
                sources.push(std::mem::replace(
                    &mut operation.state,
                    ClassicAsyncAcceptState::Ready(Err(
                        dreamvm_bif_inet::ClassicBirthFailure::Error(erly_symbols::Atom::known(
                            "closed",
                        )),
                    )),
                ));
            }
            if matches!(operation.ready(), Some(Err(_))) {
                operation
                    .rollback(self)
                    .expect("closed accept rolls back original child");
            }
            accepts.reserved.fetch_add(1, Ordering::AcqRel);
            let work = PreparedClassicAsyncAcceptWork {
                slot: PreparedClassicAsyncAcceptSlot {
                    table: Arc::clone(&self.data_notify),
                    listener: listener.clone(),
                    reference: operation.reference,
                    reserved: Arc::clone(&accepts.reserved),
                },
                operation,
            };
            self.stage_classic_async_accept_ready(work);
        }
    }

    /// Admit INET_REQ_ACCEPT on the exact original listener before any host poll.
    /// The complete byte response, operation seat and child admission precede effect.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the original response and accepted operation remain separate sources"
    )]
    pub fn prepare_classic_async_accept(
        &mut self,
        listener: &DreamPort,
        caller: &DreamPid,
        data: &[u8],
        directory: Arc<dreamvm_process::PidDirectory>,
        handle: tokio::runtime::Handle,
    ) -> (
        Result<Option<Vec<u8>>, crate::ResidentPortControlError>,
        SelectedPortRetirement,
    ) {
        use crate::ResidentPortControlError as Error;
        let mut sources = ClassicAcceptPreparation {
            directory: Some(directory),
            handle: Some(handle),
            ..Default::default()
        };
        let outcome = (|| {
            let key = self
                .require_local_port(listener)
                .map_err(|_| Error::Badarg)?;
            let Some(ClassicPortSeat::Live { port, resource, .. }) = self.classic_ports.get(&key)
            else {
                return Ok(None);
            };
            if port != listener {
                return Err(Error::Badarg);
            }
            let mut reply = Vec::new();
            reply.try_reserve_exact(7).map_err(|_| Error::SystemLimit)?;
            // inet_drv ACCEPT rejects invalid request length with the original
            // driver error response, not an erlang:port_control exception.
            if data.len() != 4 {
                reply.push(0);
                reply.extend_from_slice(b"einval");
                return Ok(Some(reply));
            }
            let raw_timeout = u32::from_be_bytes(data.try_into().expect("validated timeout bytes"));
            let timeout = (raw_timeout != u32::MAX).then_some(u64::from(raw_timeout));
            let (plan, monitors) = match resource.prepare_async_accept(
                caller,
                timeout,
                sources.handle.as_ref().expect("original runtime").clone(),
            ) {
                Ok(prepared) => prepared,
                Err(dreamvm_bif_inet::ClassicBirthFailure::Error(reason)) => {
                    let name = reason.as_str();
                    reply
                        .try_reserve(name.len().saturating_add(1))
                        .map_err(|_| Error::SystemLimit)?;
                    reply.push(0);
                    reply.extend_from_slice(name.as_bytes());
                    return Ok(Some(reply));
                }
                Err(_) => return Err(Error::Badarg),
            };
            sources.plan = Some(plan);
            let plan = sources.plan.as_ref().expect("original accept plan");
            let directory = sources.directory.as_ref().expect("original directory");
            if !directory.belongs_to_vm(plan.context().deliveries().identity_domain())
                || plan.context().owner() != Some(caller)
                || listener
                    .local_parts(plan.context().deliveries().identity_domain())
                    .is_none()
            {
                return Err(Error::Badarg);
            }
            let generation = directory
                .directory_generation(caller)
                .ok_or(Error::Badarg)?;
            sources.lifecycle = directory
                .try_admit_lifecycle()
                .map_err(|error| match error {
                    dreamvm_process::PidReserveError::Lifecycle(
                        dreamvm_resources::trace_lifecycle::TraceLifecycleRefusal::Busy,
                    ) => Error::SystemLimit,
                    _ => Error::Badarg,
                })?;
            sources.slot = Some(
                self.reserve_classic_async_accept_slot(listener)
                    .map_err(|error| match error {
                        PortIdentityError::Storage => Error::SystemLimit,
                        _ => Error::Badarg,
                    })?
                    .ok_or(Error::Badarg)?,
            );
            self.reserve_pending_port_delivery_capacity(1)
                .map_err(|_| Error::SystemLimit)?;
            self.pending_port_delivery_credits
                .fetch_add(1, Ordering::AcqRel);
            sources.completion_credit = Some(PendingPortDeliveryCredit {
                reserved: Arc::clone(&self.pending_port_delivery_credits),
                armed: true,
            });
            sources.admission = Some(
                self.prepare_classic_port_admission(
                    caller.clone(),
                    monitors,
                    Arc::clone(
                        sources
                            .plan
                            .as_ref()
                            .expect("original plan")
                            .context()
                            .deliveries(),
                    ),
                )
                .map_err(|error| match error {
                    crate::ResidentPortOpenError::SystemLimit => Error::SystemLimit,
                    _ => Error::Badarg,
                })?,
            );
            let plan = sources.plan.as_ref().expect("original plan");
            let admission = sources.admission.as_ref().expect("original child");
            let weak = match plan.registry() {
                dreamvm_bif_inet::ClassicBirthRegistry::Tcp(route) => route
                    .prepare_classic_locator(admission.port().clone(), admission.identity_domain()),
                _ => unreachable!("original listener TCP route"),
            };
            if weak.is_err() {
                self.rollback_classic_port_admission(
                    sources.admission.as_mut().expect("original child"),
                )
                .expect("original child rollback");
                return Err(Error::SystemLimit);
            }
            let reference = sources.slot.as_ref().expect("original slot").reference;
            let operation = PendingClassicAsyncAccept::bind(
                listener.clone(),
                reference,
                sources.directory.take().expect("original directory"),
                generation,
                sources.admission.take().expect("original child"),
                sources.plan.take().expect("original plan"),
                Arc::clone(&self.data_notify),
                sources.lifecycle.take(),
                sources
                    .completion_credit
                    .take()
                    .expect("original completion credit"),
            );
            match self.install_classic_async_accept(
                sources.slot.take().expect("original slot"),
                operation,
            ) {
                Ok(()) => {}
                Err((slot, mut operation)) => {
                    operation
                        .rollback(self)
                        .expect("same original child admission");
                    sources.slot = Some(slot);
                    sources.operation = Some(operation);
                    return Err(Error::Badarg);
                }
            }
            reply.push(1);
            reply.extend_from_slice(&reference.to_be_bytes());
            Ok(Some(reply))
        })();
        (
            outcome,
            SelectedPortRetirement::classic_accept_preparation(sources),
        )
    }

    /// Reserve operation storage before the child admission or host accept.
    ///
    /// # Errors
    /// Returns identity or storage refusal without a host effect.
    #[doc(hidden)]
    pub fn reserve_classic_async_accept_slot(
        &mut self,
        listener: &DreamPort,
    ) -> Result<Option<PreparedClassicAsyncAcceptSlot>, PortIdentityError> {
        let key = self.require_local_port(listener)?;
        let Some(ClassicPortSeat::Live { port, accepts, .. }) = self.classic_ports.get_mut(&key)
        else {
            return Ok(None);
        };
        if port != listener {
            return Ok(None);
        }
        let additional = accepts
            .reserved
            .load(Ordering::Acquire)
            .checked_add(1)
            .ok_or(PortIdentityError::Storage)?;
        accepts
            .operations
            .try_reserve(additional)
            .map_err(|_| PortIdentityError::Storage)?;
        let reference = accepts.next_reference;
        // OTP inet_drv.c NEW_ASYNC_ID is descriptor-local op_ref++ & 0xffff.
        accepts.next_reference = accepts.next_reference.wrapping_add(1);
        accepts.reserved.fetch_add(1, Ordering::AcqRel);
        Ok(Some(PreparedClassicAsyncAcceptSlot {
            table: Arc::clone(&self.data_notify),
            listener: listener.clone(),
            reference,
            reserved: Arc::clone(&accepts.reserved),
        }))
    }

    /// Install an unpolled original accept only after its control return commits.
    /// Refusal returns both original sources; the child admission still needs rollback.
    ///
    /// # Errors
    /// Returns original custody when the exact listener reservation no longer qualifies.
    ///
    /// # Panics
    /// Panics if original reserved operation capacity has disappeared.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original move-only accept custody without allocation"
    )]
    pub fn install_classic_async_accept(
        &mut self,
        slot: PreparedClassicAsyncAcceptSlot,
        operation: PendingClassicAsyncAccept,
    ) -> Result<(), (PreparedClassicAsyncAcceptSlot, PendingClassicAsyncAccept)> {
        if !Arc::ptr_eq(&slot.table, &self.data_notify)
            || slot.listener != operation.listener
            || slot.reference != operation.reference
        {
            return Err((slot, operation));
        }
        let Some(key) = slot.listener.local_parts(&self.identity_domain) else {
            return Err((slot, operation));
        };
        let Some(ClassicPortSeat::Live { port, accepts, .. }) = self.classic_ports.get_mut(&key)
        else {
            return Err((slot, operation));
        };
        if port != &slot.listener || !Arc::ptr_eq(&accepts.reserved, &slot.reserved) {
            return Err((slot, operation));
        }
        assert!(
            accepts.operations.len() < accepts.operations.capacity(),
            "accept retains its original operation capacity"
        );
        let nominated = operation.is_nominated();
        accepts.operations.push(operation);
        {
            self.installed_classic_accepts += 1;
        }
        drop(slot);
        if nominated {
            self.data_notify.notify_one();
        }
        Ok(())
    }

    /// Detach one nominated original source for polling outside table loans.
    /// A dead caller also selects its source for exact cancellation.
    #[doc(hidden)]
    pub fn take_classic_async_accept_work(&mut self) -> Option<PreparedClassicAsyncAcceptWork> {
        if self.installed_classic_accepts == 0 {
            return None;
        }
        for seat in self.classic_ports.values_mut() {
            let ClassicPortSeat::Live { port, accepts, .. } = seat else {
                continue;
            };
            let Some(index) = accepts
                .operations
                .iter()
                .position(|operation| operation.is_nominated() || !operation.caller_is_live())
            else {
                continue;
            };
            let operation = accepts.operations.remove(index);
            {
                self.installed_classic_accepts -= 1;
            }
            accepts.reserved.fetch_add(1, Ordering::AcqRel);
            return Some(PreparedClassicAsyncAcceptWork {
                slot: PreparedClassicAsyncAcceptSlot {
                    table: Arc::clone(&self.data_notify),
                    listener: port.clone(),
                    reference: operation.reference,
                    reserved: Arc::clone(&accepts.reserved),
                },
                operation,
            });
        }
        None
    }

    /// Restore the same source after a pending host poll or refused completion.
    ///
    /// # Errors
    /// Returns the original work if its listener has closed.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the original move-only accept custody without allocation"
    )]
    pub fn restore_classic_async_accept_work(
        &mut self,
        work: PreparedClassicAsyncAcceptWork,
    ) -> Result<(), PreparedClassicAsyncAcceptWork> {
        let PreparedClassicAsyncAcceptWork { slot, operation } = work;
        self.install_classic_async_accept(slot, operation)
            .map_err(|(slot, operation)| PreparedClassicAsyncAcceptWork { slot, operation })
    }

    /// Stage only a completed original accept in the existing delivery FIFO.
    /// The original completion credit admits publication without allocation.
    ///
    /// # Panics
    /// Panics if the operation is not Ready or lacks its original FIFO credit.
    #[doc(hidden)]
    pub fn stage_classic_async_accept_ready(&mut self, mut work: PreparedClassicAsyncAcceptWork) {
        assert!(
            work.operation.ready().is_some(),
            "only completed accepts enter delivery FIFO"
        );
        let credit = work
            .operation
            .completion_credit
            .take()
            .expect("accepted operation retains original completion credit");
        credit.consume(self);
        assert!(
            self.pending_port_deliveries.len() < self.pending_port_deliveries.capacity(),
            "accept completion uses original FIFO capacity"
        );
        self.pending_port_deliveries
            .push_back(SelectedPortDeliveryEntry::AsyncAccept(work));
        self.data_notify.notify_one();
    }

    /// Borrow the same completed source at the original delivery FIFO front.
    #[doc(hidden)]
    pub fn classic_async_accept_front(&self) -> Option<&PendingClassicAsyncAccept> {
        match self.pending_port_deliveries.front()? {
            SelectedPortDeliveryEntry::AsyncAccept(work) => Some(&work.operation),
            _ => None,
        }
    }

    /// Withdraw the completed source only for its guarded publication attempt.
    #[doc(hidden)]
    pub fn take_classic_async_accept_front(&mut self) -> Option<PreparedClassicAsyncAcceptWork> {
        self.classic_async_accept_front()?;
        match self.pending_port_deliveries.pop_front()? {
            SelectedPortDeliveryEntry::AsyncAccept(work) => Some(work),
            _ => unreachable!(),
        }
    }

    /// Restore exact completed front after prepublication refusal.
    #[doc(hidden)]
    pub fn restore_classic_async_accept_front(&mut self, work: PreparedClassicAsyncAcceptWork) {
        assert!(self.pending_port_deliveries.len() < self.pending_port_deliveries.capacity());
        self.pending_port_deliveries
            .push_front(SelectedPortDeliveryEntry::AsyncAccept(work));
    }

    /// Bind the selected source clock before any port worker is admitted.
    /// The callback returns `None` when runnable-port profiling is disabled.
    #[doc(hidden)]
    pub fn bind_selected_port_profile_timestamp(
        &self,
        source: Arc<
            dyn Fn() -> Option<(u64, dreamvm_trace::message::TraceTimestampSnapshot)> + Send + Sync,
        >,
        cancel: Arc<dyn Fn(u64) + Send + Sync>,
    ) {
        self.profile_activity.bind_timestamp(source);
        self.profile_activity.bind_cancel(cancel);
    }

    /// Borrow the oldest selected OS-port activity edge without withdrawing it.
    #[doc(hidden)]
    pub fn selected_port_profile_front(&self) -> Option<crate::PortProfileEdge> {
        self.profile_activity.front()
    }

    /// Commit delivery of the current selected OS-port activity edge.
    #[doc(hidden)]
    pub fn selected_port_profile_pop(&self) {
        self.profile_activity.pop();
    }

    /// Open a new port from the given config.
    ///
    /// Issues a fresh VM-owned port ID, spawns the OS process, and
    /// inserts the port into the table.  The port's reader task receives a
    /// clone of `self.data_notify` and fires it on each channel send, so the
    /// scheduler can wake immediately when port data arrives.
    ///
    /// Returns the VM-owned port identifier on success, or an `std::io::Error`
    /// if the OS process could not be spawned.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` with `ErrorKind::InvalidInput` (wrapping
    /// `PortIdentityError::NonLocalPid`) if `owner_pid` is not local to this
    /// table's identity domain. Otherwise propagates the `std::io::Error`
    /// from `Port::spawn_with_pending_counter` unchanged when the OS process
    /// cannot be spawned (fork/exec failure).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`) -- not reachable
    /// in practice, the ID space far exceeds any process's lifetime -- or if
    /// this table's identity domain terminalizes between the `mint_port`
    /// call and the immediately following `local_parts` lookup two lines
    /// later. The latter only happens when the last VM runtime owner is
    /// dropped mid-call (an internal shutdown race on the domain's lifecycle,
    /// not something triggered by this function's own arguments).
    ///
    /// OTP: `open_port({spawn_executable, Path}, Opts)` and the `open_driver`
    /// port-open path.
    pub fn open_port(
        &mut self,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Os)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port table storage exhausted",
                )
            })?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port admission capacity exhausted",
                )
            })?
            .with_parallelism(config.parallelism);
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));

        let signals = signals.with_profile_activity(Arc::clone(&self.profile_activity));
        let port = Port::spawn_with_pending_counter(
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
            &self.environment,
        )?;

        let mut port = port;

        port.bind_profile_activity(Arc::clone(&self.profile_activity));
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);

        live_reservation.commit(
            key,
            &dream_id,
            &self
                .ports
                .get(&key)
                .expect("published original port")
                .owner_pid,
        );
        Ok(dream_id)
    }

    /// Open a non-spawning `open_port({fd, In, Out}, Opts)` port.
    ///
    /// Issues a fresh port ID, resolves the inherited descriptors `in_fd` /
    /// `out_fd` to safe stdio handles (see [`Port::open_fd`]), and inserts the
    /// resulting port into the same map as spawn ports, so it reuses the
    /// reader-drain, write, close, and owner-exit machinery unchanged.
    ///
    /// Returns `std::io::Error` (`ErrorKind::Unsupported`) for any descriptor
    /// pair outside the safe standard set; the caller maps that to `badarg`.
    ///
    /// # Errors
    ///
    /// Returns `std::io::Error` if the OS descriptors cannot be wrapped or the
    /// port stream cannot be opened.
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    ///
    /// OTP: the `fd` driver.
    pub fn open_fd_port(
        &mut self,
        in_fd: i64,
        out_fd: i64,
        config: &PortConfig,
        owner_pid: DreamPid,
        handle: &tokio::runtime::Handle,
    ) -> Result<DreamPort, std::io::Error> {
        self.require_local_pid(&owner_pid)
            .map_err(Self::invalid_owner)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Os)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port table storage exhausted",
                )
            })?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| {
                std::io::Error::new(
                    std::io::ErrorKind::OutOfMemory,
                    "port admission capacity exhausted",
                )
            })?
            .with_parallelism(config.parallelism);
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        let notify = Arc::clone(&self.data_notify);
        let pending = Arc::clone(&self.pending_messages);
        let signals = PortDeliverySignals::shared(notify, pending, Arc::clone(&self.io_accounting));

        let signals = signals.with_profile_activity(Arc::clone(&self.profile_activity));
        let port = Port::open_fd_with_pending_counter(
            in_fd,
            out_fd,
            config,
            dream_id.clone(),
            owner_pid,
            handle,
            signals,
        )?;

        let mut port = port;

        port.bind_profile_activity(Arc::clone(&self.profile_activity));
        let key = dream_id
            .local_parts(&self.identity_domain)
            .expect("newly minted port belongs to this table");
        self.ports.insert(key, port);

        live_reservation.commit(
            key,
            &dream_id,
            &self
                .ports
                .get(&key)
                .expect("published original port")
                .owner_pid,
        );
        Ok(dream_id)
    }

    /// Reserve one source-free encoded event for a selected IP tracer.
    ///
    /// The caller supplies a complete ETF term, including version byte 131.
    /// The frame and possible drop notice are allocated before any queue
    /// mutation. A missing local tracer consumes the event without delivery;
    /// storage refusal returns the exact original bytes for retry.
    #[doc(hidden)]
    pub fn prepare_selected_encoded_ip_trace(
        &mut self,
        port: &DreamPort,
        payload: Vec<u8>,
    ) -> Result<Option<PreparedSelectedIpTrace<'_>>, (PortIdentityError, Vec<u8>)> {
        let id = match self.require_local_port(port) {
            Ok(id) => id,
            Err(error) => return Err((error, payload)),
        };
        let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) else {
            return Ok(None);
        };
        let frame = tracer
            .prepare_encoded(payload)
            .map_err(|payload| (PortIdentityError::Storage, payload))?;
        let profile_activity = match self
            .profile_activity
            .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
        {
            Ok(activity) => activity,
            Err(()) => return Err((PortIdentityError::Storage, frame.into_payload())),
        };
        Ok(Some(PreparedSelectedIpTrace {
            tracer,
            frame,
            profile_activity,
        }))
    }

    /// Admit a complete ordered selected IP trace fanout before any queue
    /// mutation. A refusal returns every exact versioned payload in source
    /// order, including frames already prepared during this attempt.
    // The rejection carries the exact ordered source cohort alongside its
    // reason; keep that ownership contract visible in the existing signature.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn prepare_selected_encoded_ip_trace_batch(
        &mut self,
        mut payloads: Vec<(DreamPort, Vec<u8>)>,
    ) -> Result<PreparedSelectedIpTraceBatch, (PortIdentityError, Vec<(DreamPort, Vec<u8>)>)> {
        let mut counts = HashMap::<u64, usize>::new();
        if counts.try_reserve(payloads.len()).is_err() {
            return Err((PortIdentityError::Storage, payloads));
        }
        for (port, _) in &payloads {
            let id = match self.require_local_port(port) {
                Ok(id) => id,
                Err(error) => return Err((error, payloads)),
            };
            if !self.ip_tracers.contains_key(&id) {
                continue;
            }
            let count = counts.entry(id).or_default();
            let Some(next) = count.checked_add(1) else {
                return Err((PortIdentityError::Storage, payloads));
            };
            *count = next;
        }
        for (id, count) in counts {
            let (tracer, _, _, _) = self
                .ip_tracers
                .get_mut(&id)
                .expect("a preflighted tracer remains in the borrowed table");
            if tracer.reserve_encoded_batch(count).is_err() {
                return Err((PortIdentityError::Storage, payloads));
            }
        }
        let mut entries = Vec::new();
        if entries.try_reserve_exact(payloads.len()).is_err() {
            return Err((PortIdentityError::Storage, payloads));
        }
        while let Some((port, payload)) = payloads.pop() {
            let id = self
                .require_local_port(&port)
                .expect("one preflighted port keeps its local identity");
            let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) else {
                // A closed tracer consumes its event without queue publication.
                entries.push(PreparedSelectedIpTraceBatchEntry::Skipped(port, payload));
                continue;
            };
            let prepared = match tracer.prepare_encoded(payload) {
                Ok(frame) => match self
                    .profile_activity
                    .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                {
                    Ok(activity) => Ok(PreparedSelectedIpTraceBatchEntry::Ready(
                        port.clone(),
                        id,
                        frame,
                        activity,
                    )),
                    Err(()) => Err(frame.into_payload()),
                },
                Err(payload) => Err(payload),
            };
            match prepared {
                Ok(entry) => entries.push(entry),
                Err(payload) => {
                    payloads.push((port, payload));
                    while let Some(entry) = entries.pop() {
                        match entry {
                            PreparedSelectedIpTraceBatchEntry::Skipped(port, payload) => {
                                payloads.push((port, payload));
                            }
                            PreparedSelectedIpTraceBatchEntry::Ready(port, _, frame, _) => {
                                payloads.push((port, frame.into_payload()));
                            }
                        }
                    }
                    return Err((PortIdentityError::Storage, payloads));
                }
            }
        }
        Ok(PreparedSelectedIpTraceBatch { entries })
    }

    /// Admit a complete mixed fanout of versioned ETF trace commands before
    /// any OS descriptor, RAM driver, or IP queue observes an event. Every
    /// refusal restores the exact input bytes and source order. A local Port
    /// that has already closed is an ordinary skipped route.
    // Every rejected route returns its original bytes and identity in order.
    // Keep that source-conservation contract explicit in this signature.
    #[allow(clippy::type_complexity)]
    #[doc(hidden)]
    pub fn prepare_selected_trace_port_batch(
        &mut self,
        mut payloads: Vec<(DreamPort, Vec<u8>)>,
    ) -> Result<
        PreparedSelectedTracePortBatch,
        (SelectedTracePortBatchError, Vec<(DreamPort, Vec<u8>)>),
    > {
        let mut ip_counts = HashMap::<u64, usize>::new();
        if ip_counts.try_reserve(payloads.len()).is_err() {
            return Err((SelectedTracePortBatchError::Storage, payloads));
        }
        for (port, payload) in &payloads {
            if payload.first() != Some(&131) {
                return Err((SelectedTracePortBatchError::InvalidPayload, payloads));
            }
            let id = match self.require_local_port(port) {
                Ok(id) => id,
                Err(error) => {
                    return Err((SelectedTracePortBatchError::Identity(error), payloads));
                }
            };
            if self.ip_tracers.contains_key(&id) {
                let count = ip_counts.entry(id).or_default();
                let Some(next) = count.checked_add(1) else {
                    return Err((SelectedTracePortBatchError::Storage, payloads));
                };
                *count = next;
            }
        }
        for (id, count) in ip_counts {
            let (tracer, _, _, _) = self
                .ip_tracers
                .get_mut(&id)
                .expect("one preflighted IP tracer remains under the table borrow");
            if tracer.reserve_encoded_batch(count).is_err() {
                return Err((SelectedTracePortBatchError::Storage, payloads));
            }
        }
        let mut entries = Vec::new();
        if entries.try_reserve_exact(payloads.len()).is_err() {
            return Err((SelectedTracePortBatchError::Storage, payloads));
        }
        while let Some((port, payload)) = payloads.pop() {
            let id = self
                .require_local_port(&port)
                .expect("one preflighted local Port retains its identity");
            let prepared = if let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&id) {
                match tracer.prepare_encoded(payload) {
                    Ok(frame) => match self
                        .profile_activity
                        .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                    {
                        Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::Ip(
                            port.clone(),
                            id,
                            frame,
                            activity,
                        )),
                        Err(()) => {
                            Err((SelectedTracePortBatchError::Storage, frame.into_payload()))
                        }
                    },
                    Err(payload) => Err((SelectedTracePortBatchError::Storage, payload)),
                }
            } else if let Some((file, _, _)) = self.ram_files.get(&id) {
                match self
                    .profile_activity
                    .reserve(port.clone(), Arc::clone(&file.profile_active_workers))
                {
                    Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::Ram(
                        port.clone(),
                        id,
                        payload,
                        activity,
                    )),
                    Err(()) => Err((SelectedTracePortBatchError::Storage, payload)),
                }
            } else if let Some((driver, ..)) = self.inet_drivers.get(&id) {
                assert!(
                    driver.selected_profile_output_is_unconnected(),
                    "connected inet profile output needs a prepared driver effect"
                );
                Ok(PreparedSelectedTracePortBatchEntry::InetUnconnected(
                    port.clone(),
                    id,
                    payload,
                ))
            } else if let Some(file) = self.ports.get(&id).filter(|p| p.is_file_tracer()) {
                if !file.file_tracer_is_live() {
                    Ok(PreparedSelectedTracePortBatchEntry::Skipped(
                        port.clone(),
                        payload,
                    ))
                } else if u32::try_from(payload.len()).is_err() {
                    Err((SelectedTracePortBatchError::InvalidPayload, payload))
                } else {
                    match self
                        .profile_activity
                        .reserve(port.clone(), file.profile_active_workers())
                    {
                        Ok(activity) => Ok(PreparedSelectedTracePortBatchEntry::File(
                            port.clone(),
                            id,
                            payload,
                            activity,
                        )),
                        Err(()) => Err((SelectedTracePortBatchError::Storage, payload)),
                    }
                }
            } else if let Some(os_port) = self.ports.get(&id).filter(|port| !port.closed) {
                os_port
                    .prepare_selected_trace_write(payload)
                    .map(|write| PreparedSelectedTracePortBatchEntry::Os(port.clone(), id, write))
                    .map_err(|(error, payload)| {
                        let reason = match error {
                            crate::SelectedPortWriteError::Badarg => {
                                SelectedTracePortBatchError::InvalidPayload
                            }
                            crate::SelectedPortWriteError::SystemLimit => {
                                SelectedTracePortBatchError::Storage
                            }
                        };
                        (reason, payload)
                    })
            } else {
                Ok(PreparedSelectedTracePortBatchEntry::Skipped(
                    port.clone(),
                    payload,
                ))
            };
            match prepared {
                Ok(entry) => entries.push(entry),
                Err((reason, payload)) => {
                    payloads.push((port, payload));
                    while let Some(entry) = entries.pop() {
                        payloads.push(entry.into_source());
                    }
                    return Err((reason, payloads));
                }
            }
        }
        Ok(PreparedSelectedTracePortBatch { entries })
    }

    /// `true` if the VM-owned identifier names a registered IP-tracer port.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_ip_tracer(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self
            .ip_tracers
            .contains_key(&self.require_local_port(port)?))
    }

    /// `true` if any IP-tracer port is registered in this table.
    pub fn has_ip_tracers(&self) -> bool {
        !self.ip_tracers.is_empty()
    }

    /// The TCP port an IP-tracer is listening on (or connected through), if the
    /// numeric ID names a registered IP tracer.
    ///
    /// For the ephemeral (`open_port({spawn, "trace_ip_drv 0 ..."})`) case this
    /// is the OS-assigned port the remote `dbg:trace_client(ip, Host, PortNo)`
    /// must connect to (the OTP `$p` get-listen-port control message).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn ip_tracer_local_port(&self, port: &DreamPort) -> Result<Option<u16>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self
            .ip_tracers
            .get(&port_id)
            .and_then(|(tracer, _, _, _)| tracer.local_port().ok()))
    }

    /// Observe the actual installed control callback family before RECEIVE.
    /// No driver operation or reply decoding occurs at this boundary.
    #[doc(hidden)]
    pub fn selected_control_callback_available(
        &self,
        port: &DreamPort,
    ) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self.port_exists(id)
            && (self.ip_tracers.contains_key(&id)
                || self
                    .ports
                    .get(&id)
                    .is_some_and(|port| port.file_tracer_is_live())
                || self.inet_drivers.contains_key(&id)
                || self.classic_ports.contains_key(&id)))
    }

    /// Prepare an IP `$p` or file `$f` callback without publishing profile edges.
    ///
    /// `Ok(None)` means this Port belongs to a different driver. Each linked
    /// tracer rejects operations outside its own callback with `badarg`.
    #[doc(hidden)]
    pub fn prepare_tracer_control(
        &mut self,
        port: &DreamPort,
        operation: u32,
    ) -> Result<Option<PreparedTracerPortControl<'_>>, crate::ResidentPortControlError> {
        let id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        let (reply, reply_len, binary_reply, workers) =
            if let Some((tracer, _, _, _)) = self.ip_tracers.get(&id) {
                if operation != u32::from(b'p') {
                    return Err(crate::ResidentPortControlError::Badarg);
                }
                let port = tracer
                    .local_port()
                    .map_err(|_| crate::ResidentPortControlError::Badarg)?;
                let [high, low] = port.to_be_bytes();
                (
                    [0, high, low],
                    3,
                    true,
                    Arc::clone(&tracer.profile_active_workers),
                )
            } else if let Some(file) = self.ports.get(&id).filter(|p| p.is_file_tracer()) {
                if operation != u32::from(b'f') || !file.file_tracer_is_live() {
                    return Err(crate::ResidentPortControlError::Badarg);
                }
                // Unbuffered regular-file writes complete in the same exclusive
                // driver turn; there is no deferred writer to flush or overtake.
                ([0, 0, 0], 1, false, file.profile_active_workers())
            } else {
                return Ok(None);
            };
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), workers)
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        Ok(Some(PreparedTracerPortControl {
            _table_borrow: std::marker::PhantomData,
            reply,
            reply_len,
            binary_reply,
            profile_activity,
        }))
    }

    /// Flush queued IP-tracer frames and retain fatal outcomes in the original FIFO.
    ///
    /// Listener-backed client failure returns to listening. A direct-connected
    /// fatal source stays in its installed driver until the scheduler consumes
    /// its exact Exit front through canonical close and source retirement.
    /// Already retained Exit sources are not polled or appended again.
    ///
    /// # Errors
    /// Returns storage refusal before polling any driver when the original
    /// delivery FIFO cannot admit every possible fatal outcome.
    pub fn flush_ip_tracers(&mut self) -> Result<bool, PortIdentityError> {
        self.reserve_pending_port_delivery_capacity(self.ip_tracers.len())?;
        let mut retained = false;
        for (id, (tracer, port, owner, _)) in &mut self.ip_tracers {
            if self.pending_port_deliveries.iter().any(|delivery| {
                delivery.driver().is_some_and(|delivery| {
                    delivery.port == *port && matches!(delivery.message, PortMessage::Exit)
                })
            }) {
                continue;
            }
            if tracer.flush().is_err() {
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.clone(),
                        owner: owner.clone(),
                        binary_mode: false,
                        owner_linked: self.id_gen.selected_port_linked_to(*id, owner),
                        message: PortMessage::Exit,
                    }));
                retained = true;
            }
        }
        Ok(retained)
    }

    /// Register an in-VM `ram_file_drv` port and return its fresh VM-owned
    /// identifier.
    ///
    /// `binary_mode` reflects the `binary` open-port option (it governs how the
    /// data-reply tail is delivered to the owner). The buffer is empty until the
    /// first `RAM_FILE_OPEN` command arrives via [`Self::write`].
    ///
    /// OTP: `erlang:open_port({spawn, "ram_file_drv"}, Opts)`; `ram_file.erl`
    /// `ll_open`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPid` if `owner_pid` is not local
    /// to this table's identity domain (an `External` pid, or a pid minted
    /// by a different `VmIdentityDomain`).
    ///
    /// # Panics
    ///
    /// Panics if `self.id_gen.next()` has produced `2^60` or more port
    /// numbers (`mint_port` returns `PortNumberOutOfRange`, not reachable in
    /// practice), or if this table's identity domain terminalizes between
    /// the `mint_port` call and the immediately following `local_parts`
    /// lookup two lines later -- an internal VM-shutdown race on the
    /// domain's lifecycle, not something triggered by this function's own
    /// arguments.
    pub fn register_ram_file(
        &mut self,
        binary_mode: bool,
        owner_pid: DreamPid,
    ) -> Result<DreamPort, PortIdentityError> {
        self.require_local_pid(&owner_pid)?;

        self.reserve_selected_port_slot(SelectedPortSlotKind::Ram)?;

        let live_reservation = self
            .id_gen
            .reserve_selected_port_live(self.home)
            .map_err(|_| PortIdentityError::Storage)?;
        let dream_id = self
            .identity_domain
            .mint_port(self.id_gen.next())
            .expect("port generator stays within OTP's numeric bound");
        self.ram_files.insert(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            (RamFilePort::new(binary_mode), dream_id.clone(), owner_pid),
        );

        live_reservation.commit(
            dream_id
                .local_parts(&self.identity_domain)
                .expect("newly minted port belongs to this table"),
            &dream_id,
            &self
                .ram_files
                .get(&dream_id.local_parts(&self.identity_domain).unwrap())
                .expect("original RAM port")
                .2,
        );
        Ok(dream_id)
    }

    /// `true` if the VM-owned identifier names a registered ram-file port.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_ram_file(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self.ram_files.contains_key(&self.require_local_port(port)?))
    }

    /// The binary-mode flag of a ram_file port, if the ID names one.
    ///
    /// Governs how the scheduler builds the `{Port, {data, Reply}}` term: in
    /// binary mode the data-reply tail is an improper binary list tail; in list
    /// mode it is appended as ordinary list elements.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn ram_file_binary_mode(
        &self,
        port: &DreamPort,
    ) -> Result<Option<bool>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        Ok(self.ram_files.get(&port_id).map(|(r, _, _)| r.binary_mode))
    }

    /// Look up a port by a VM-owned identifier.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn get(&self, port: &DreamPort) -> Result<Option<&Port>, PortIdentityError> {
        Ok(self.ports.get(&self.require_local_port(port)?))
    }

    /// Snapshot the common metadata of any live port kind.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn info_snapshot(
        &self,
        port: &DreamPort,
    ) -> Result<Option<PortInfoSnapshot>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        if let Some(port) = self.ports.get(&id) {
            return Ok(Some(PortInfoSnapshot {
                id: port.id.clone(),
                owner: port.owner_pid.clone(),
                owner_linked: self.owner_linked_key(id),
                name: port.name.clone(),
                input_bytes: port.bytes_in.load(Ordering::Relaxed),
                output_bytes: port.bytes_out.load(Ordering::Relaxed),
                queue_bytes: port.queue_size(),
                os_pid: port.os_pid,
            }));
        }
        if let Some((ram, port, owner)) = self.ram_files.get(&id) {
            return Ok(Some(PortInfoSnapshot {
                id: port.clone(),
                owner: owner.clone(),
                owner_linked: self.owner_linked_key(id),
                name: ram.name.clone(),
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: 0,
                os_pid: None,
            }));
        }

        if let Some((driver, port, owner, ..)) = self.inet_drivers.get(&id) {
            return Ok(Some(PortInfoSnapshot {
                id: port.clone(),
                owner: owner.clone(),
                owner_linked: self.owner_linked_key(id),
                name: driver.name().to_owned(),
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: 0,
                os_pid: None,
            }));
        }

        Ok(None)
    }

    /// Snapshot actual endpoints from the original shared canonical live index.
    /// Pending reservations are excluded; a controlling owner is not a link
    /// mirror. No process-side port-link index is maintained.
    ///
    /// # Errors
    /// Returns identity or storage refusal without changing any table row.
    #[doc(hidden)]
    pub fn linked_ports_for_owner(
        &self,
        owner: &DreamPid,
    ) -> Result<Vec<DreamPort>, PortIdentityError> {
        self.require_local_pid(owner)?;
        self.membership
            .linked_ports(owner)
            .map_err(|_| PortIdentityError::Storage)
    }

    /// Observe one original local classic seat linked to the exiting process.
    /// This borrows the actual graph; a connected owner without a link is not
    /// an exit-signal endpoint. Removing one seat or endpoint makes progress
    /// without a second owner index or a snapshot allocation.
    #[doc(hidden)]
    #[must_use]
    pub fn first_classic_linked_port(&self, owner: &DreamPid) -> Option<DreamPort> {
        self.classic_ports.iter().find_map(|(id, seat)| {
            let ClassicPortSeat::Live { port, .. } = seat else {
                return None;
            };
            self.id_gen
                .selected_port_linked_to(*id, owner)
                .then(|| port.clone())
        })
    }

    /// Borrow the actual endpoint of any original local canonical Live seat.
    /// Connected ownership alone never grants an owner-exit signal endpoint.
    #[doc(hidden)]
    #[must_use]
    pub fn port_linked_to(&self, port: &DreamPort, owner: &DreamPid) -> bool {
        port.local_parts(&self.identity_domain).is_some_and(|id| {
            self.port_exists(id)
                && self.id_gen.selected_port_identity(id).as_ref() == Some(port)
                && self.id_gen.selected_port_linked_to(id, owner)
        })
    }

    /// Withdraw the exact broken endpoint when a normal exit is ignored by
    /// a different connected process. No driver close occurs on this path.
    #[doc(hidden)]
    pub fn withdraw_port_exit_link(&mut self, port: &DreamPort, owner: &DreamPid) {
        if self.port_linked_to(port, owner) {
            let id = port
                .local_parts(&self.identity_domain)
                .expect("the original live endpoint was qualified");
            self.id_gen.unlink_selected_port(id, owner);
        }
    }

    /// Prepare the node-wide unordered `ports/0` destination build input.
    ///
    /// Capacity is reserved before any identity is cloned into the result.
    #[doc(hidden)]
    pub fn selected_ports_plan(&self) -> Result<crate::ResidentPortBuildPlan, PortIdentityError> {
        Ok(crate::ResidentPortBuildPlan::Ports(
            self.id_gen.selected_port_identities()?,
        ))
    }

    /// Prepare one selected `port_info/1,2` destination build input.
    #[doc(hidden)]
    pub fn selected_port_info_plan(
        &self,
        port: &DreamPort,
        item: Option<crate::ResidentPortInfoItem>,
        registered_name: Option<AtomIndex>,
    ) -> Result<crate::ResidentPortBuildPlan, PortIdentityError> {
        let id = self.require_local_port(port)?;
        let needs_monitored_by =
            item.is_none() || matches!(item, Some(crate::ResidentPortInfoItem::MonitoredBy));
        let monitored = if needs_monitored_by {
            self.monitored_by.get(&id).map_or(&[][..], Vec::as_slice)
        } else {
            &[]
        };
        let mut monitored_by = Vec::new();
        monitored_by
            .try_reserve_exact(monitored.len())
            .map_err(|_| PortIdentityError::Storage)?;
        monitored_by.extend(monitored.iter().map(|monitor| monitor.observer.clone()));
        Ok(crate::ResidentPortBuildPlan::Info {
            snapshot: self.selected_info_snapshot(id, item)?,
            item,
            registered_name,
            monitored_by,
        })
    }

    /// Reserve both profile edges for one live `port_info/1,2` callback.
    /// A closed local port has no driver callback and returns `None`.
    #[doc(hidden)]
    pub fn prepare_port_info_activity(
        &self,
        port: &DreamPort,
    ) -> Result<Option<PreparedPortInfoActivity>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        if !self.port_exists(id) {
            return Ok(None);
        }
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), self.selected_profile_workers_for_port(id))
            .map_err(|()| PortIdentityError::Storage)?;
        Ok(Some(PreparedPortInfoActivity { profile_activity }))
    }

    fn selected_info_snapshot(
        &self,
        id: u64,
        item: Option<crate::ResidentPortInfoItem>,
    ) -> Result<Option<crate::ResidentPortInfoSnapshot>, PortIdentityError> {
        let Some(parallelism) = self.id_gen.selected_port_parallelism(id) else {
            return Ok(None);
        };
        let links = || {
            if item.is_none() || matches!(item, Some(crate::ResidentPortInfoItem::Links)) {
                self.id_gen.selected_port_links(id)
            } else {
                Ok(Vec::new())
            }
        };
        let needs_name = item.is_none()
            || matches!(
                item,
                Some(crate::ResidentPortInfoItem::Name | crate::ResidentPortInfoItem::Memory)
            );
        let try_name = |name: &str| {
            if !needs_name {
                return Ok(None);
            }
            let mut selected = String::new();
            selected
                .try_reserve_exact(name.len())
                .map_err(|_| PortIdentityError::Storage)?;
            selected.push_str(name);
            Ok(Some(selected))
        };
        if let Some(port) = self.ports.get(&id) {
            return Ok(Some(crate::ResidentPortInfoSnapshot {
                parallelism,
                id: port.id.clone(),
                owner: port.owner_pid.clone(),
                links: links()?,
                name: try_name(&port.name)?,
                input_bytes: port.bytes_in.load(Ordering::Relaxed),
                output_bytes: port.bytes_out.load(Ordering::Relaxed),
                queue_bytes: port.queue_size(),
                os_pid: port.os_pid,
            }));
        }
        if let Some((ram, port, owner)) = self.ram_files.get(&id) {
            return Ok(Some(crate::ResidentPortInfoSnapshot {
                parallelism,
                id: port.clone(),
                owner: owner.clone(),
                links: links()?,
                name: try_name(&ram.name)?,
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: 0,
                os_pid: None,
            }));
        }
        if let Some((driver, port, owner, ..)) = self.inet_drivers.get(&id) {
            return Ok(Some(crate::ResidentPortInfoSnapshot {
                parallelism,
                id: port.clone(),
                owner: owner.clone(),
                links: links()?,
                name: try_name(driver.name())?,
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: 0,
                os_pid: None,
            }));
        }
        if let Some((tracer, port, owner, name)) = self.ip_tracers.get(&id) {
            return Ok(Some(crate::ResidentPortInfoSnapshot {
                parallelism,
                id: port.clone(),
                owner: owner.clone(),
                links: links()?,
                name: try_name(name)?,
                input_bytes: 0,
                output_bytes: 0,
                queue_bytes: tracer.queued_bytes() as u64,
                os_pid: None,
            }));
        }
        if let Some(ClassicPortSeat::Live { port, resource, .. }) = self.classic_ports.get(&id) {
            let Some(snapshot) = resource.info_snapshot() else {
                return Ok(None);
            };
            return Ok(Some(crate::ResidentPortInfoSnapshot {
                parallelism,
                id: port.clone(),
                owner: snapshot.owner,
                links: links()?,
                name: try_name(snapshot.name)?,
                input_bytes: snapshot.input,
                output_bytes: snapshot.output,
                queue_bytes: snapshot.queue,
                os_pid: None,
            }));
        }
        Ok(None)
    }

    /// Prepare one selected `port_get_data/1` destination build input.
    #[doc(hidden)]
    pub fn selected_port_data_plan(
        &self,
        port: &DreamPort,
    ) -> Result<Option<crate::ResidentPortBuildPlan>, PortIdentityError> {
        Ok(self
            .get_port_data_owned(port)?
            .map(crate::ResidentPortBuildPlan::Data))
    }

    /// Return the current owner without allocating the public info snapshot.
    ///
    /// # Errors
    ///
    /// Returns [`PortIdentityError::NonLocalPort`] for an identity outside
    /// this table's VM domain.
    pub fn owner_snapshot(&self, port: &DreamPort) -> Result<Option<DreamPid>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        if let Some(port) = self.ports.get(&id) {
            return Ok(Some(port.owner_pid.clone()));
        }
        if let Some((_ram, _port, owner)) = self.ram_files.get(&id) {
            return Ok(Some(owner.clone()));
        }

        if let Some((_driver, _port, owner, ..)) = self.inet_drivers.get(&id) {
            return Ok(Some(owner.clone()));
        }
        if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) {
            return Ok(resource.owner());
        }
        Ok(self
            .ip_tracers
            .get(&id)
            .map(|(_tracer, _port, owner, _name)| owner.clone()))
    }

    /// Validate one selected live port and reserve its complete monitor-DOWN
    /// cohort before any destructive close mutation.
    ///
    /// A dead local port returns `Ok(None)`. Reservation failure leaves the
    /// live port, owner link, monitor set, and pending-DOWN queue unchanged.
    #[doc(hidden)]
    pub fn prepare_port_close(
        &mut self,
        port: &DreamPort,
    ) -> Result<Option<PreparedPortClose<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        let owner = if let Some(port) = self.ports.get(&id) {
            port.owner_pid.clone()
        } else if let Some((_ram, _port, owner)) = self.ram_files.get(&id) {
            owner.clone()
        } else if let Some((_driver, _port, owner, ..)) = self.inet_drivers.get(&id) {
            owner.clone()
        } else if let Some((_tracer, _port, owner, _name)) = self.ip_tracers.get(&id) {
            owner.clone()
        } else if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) {
            let Some(owner) = resource.owner() else {
                return Ok(None);
            };
            owner
        } else {
            return Ok(None);
        };
        let accept_sources = self.prepare_classic_accept_close_sources(id)?;
        let links = self.id_gen.selected_port_links(id)?;
        let down_count = self.monitored_by.get(&id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), self.selected_profile_workers_for_port(id))
            .map_err(|()| PortIdentityError::Storage)?;
        Ok(Some(PreparedPortClose {
            table: self,
            port: port.clone(),
            owner,
            links,
            deliver_closed: false,
            profile_activity,
            accept_sources,
        }))
    }

    /// Prepare a bang-op close and its owner acknowledgement before removal.
    #[doc(hidden)]
    pub fn prepare_port_bang_close(
        &mut self,
        port: &DreamPort,
        connected: &DreamPid,
    ) -> Result<Option<PreparedPortClose<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        self.require_local_pid(connected)?;
        let Some(owner) = self.owner_snapshot(port)? else {
            return Ok(None);
        };
        if &owner != connected {
            return Ok(None);
        }
        let accept_sources = self.prepare_classic_accept_close_sources(id)?;
        let links = self.id_gen.selected_port_links(id)?;
        let down_count = self.monitored_by.get(&id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        self.reserve_pending_port_delivery_capacity(1)?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), self.selected_profile_workers_for_port(id))
            .map_err(|()| PortIdentityError::Storage)?;
        Ok(Some(PreparedPortClose {
            table: self,
            port: port.clone(),
            owner,
            links,
            deliver_closed: true,
            profile_activity,
            accept_sources,
        }))
    }

    /// Look up a port by a VM-owned identifier (mutable).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn get_mut(&mut self, port: &DreamPort) -> Result<Option<&mut Port>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self.ports.get_mut(&id))
    }

    /// Write selected bytes through the decoded default command policy.
    #[doc(hidden)]
    pub fn write(
        &mut self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<PortWrite, crate::SelectedPortWriteError> {
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(data.len())
            .map_err(|_| crate::SelectedPortWriteError::SystemLimit)?;
        owned.extend_from_slice(data);
        match self.write_owned_command_policy(
            port,
            owned,
            crate::ResidentPortCommandPolicy::default(),
        ) {
            Ok(crate::ResidentPortCommandAdmission::Write(write)) => Ok(write),
            Ok(crate::ResidentPortCommandAdmission::Busy) => {
                unreachable!("the default selected command policy parks on busy")
            }
            Err(crate::ResidentPortCommandError::Badarg)
            | Err(crate::ResidentPortCommandError::Notsup) => {
                Err(crate::SelectedPortWriteError::Badarg)
            }
            Err(crate::ResidentPortCommandError::SystemLimit) => {
                Err(crate::SelectedPortWriteError::SystemLimit)
            }
        }
    }

    /// Write owned bytes and retain one selected send return through a park.
    #[doc(hidden)]
    pub fn write_owned_return(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        return_value: crate::SelectedPortWriteReturn,
    ) -> Result<
        PortWrite,
        (
            crate::SelectedPortWriteError,
            crate::SelectedPortWriteReturn,
        ),
    > {
        let port_id = match self.require_local_port(port) {
            Ok(port_id) => port_id,
            Err(_) => return Err((crate::SelectedPortWriteError::Badarg, return_value)),
        };
        if let Some((ram, _, _)) = self.ram_files.get_mut(&port_id) {
            let prepared = match ram.prepare_command(&data) {
                Ok(prepared) => prepared,
                Err(crate::ram_file::RamFilePrepareError::Storage) => {
                    return Err((crate::SelectedPortWriteError::SystemLimit, return_value));
                }
            };
            self.io_accounting.record_output(data.len());
            if let Some(prepared) = prepared {
                prepared.commit(ram);
                self.pending_messages.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(PortWrite {
                outcome: crate::SelectedPortWriteOutcome::Return(
                    dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(return_value),
                ),
                suspended: false,
            });
        }
        if !self.ports.contains_key(&port_id) {
            return Err((crate::SelectedPortWriteError::Badarg, return_value));
        }
        let (already_busy, port_ident) = {
            let port = self
                .ports
                .get(&port_id)
                .expect("the selected write validated the exact live port");
            (port.selected_busy_snapshot(), port.id.clone())
        };
        let current_pid = dreamvm_resources::async_bif::current_pid();
        if already_busy
            && let Err(error) = self.reserve_selected_busy_suspend(current_pid.is_some())
        {
            return Err((error, return_value));
        }
        if !already_busy {
            let port = self
                .ports
                .get_mut(&port_id)
                .expect("the selected write validated the exact live port");
            match port.write_owned_with_busy_snapshot(data, false) {
                Ok(write) => {
                    drop(write.outcome);
                    return Ok(PortWrite {
                        outcome: crate::SelectedPortWriteOutcome::Return(
                            dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                                return_value,
                            ),
                        ),
                        suspended: false,
                    });
                }
                Err(error) => return Err((error, return_value)),
            }
        }

        let port = self
            .ports
            .get_mut(&port_id)
            .expect("the selected write validated the exact live port");
        let write = port.write_owned_return_with_busy_snapshot(data, return_value, true)?;
        if let Some(pid) = current_pid {
            self.record_busy_suspend(pid, port_ident);
        }
        debug_assert!(write.suspended);
        Ok(write)
    }

    /// Apply one decoded selected command policy with a single busy read.
    ///
    /// `force` rejects every current DREAM driver as `notsup`. `nosuspend`
    /// returns `Busy` without framing or accounting bytes when the sole busy
    /// snapshot is set. An ordinary busy command reserves its system-monitor
    /// event before the driver accepts the payload, then passes that same
    /// snapshot into the asynchronous write.
    #[doc(hidden)]
    pub fn write_owned_command_policy(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        policy: crate::ResidentPortCommandPolicy,
    ) -> Result<crate::ResidentPortCommandAdmission, crate::ResidentPortCommandError> {
        let map_error = |error: crate::SelectedPortWriteError| match error {
            crate::SelectedPortWriteError::Badarg => crate::ResidentPortCommandError::Badarg,
            crate::SelectedPortWriteError::SystemLimit => {
                crate::ResidentPortCommandError::SystemLimit
            }
        };
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if policy.force {
            return Err(crate::ResidentPortCommandError::Notsup);
        }
        if let Some((ram, _, _)) = self.ram_files.get_mut(&port_id) {
            let prepared = ram.prepare_command(&data).map_err(
                |crate::ram_file::RamFilePrepareError::Storage| {
                    crate::ResidentPortCommandError::SystemLimit
                },
            )?;
            self.io_accounting.record_output(data.len());
            if let Some(prepared) = prepared {
                prepared.commit(ram);
                self.pending_messages.fetch_add(1, Ordering::Relaxed);
            }
            return Ok(crate::ResidentPortCommandAdmission::Write(PortWrite {
                outcome: crate::SelectedPortWriteOutcome::Command(
                    dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                        crate::PortWriteCompletion::Success,
                    ),
                ),
                suspended: false,
            }));
        }
        let Some(already_busy) = self.ports.get(&port_id).map(Port::selected_busy_snapshot) else {
            return Err(crate::ResidentPortCommandError::Badarg);
        };
        if policy.nosuspend && already_busy {
            return Ok(crate::ResidentPortCommandAdmission::Busy);
        }
        let current_pid = dreamvm_resources::async_bif::current_pid();
        if already_busy {
            self.reserve_selected_busy_suspend(current_pid.is_some())
                .map_err(map_error)?;
        }
        let port = self
            .ports
            .get_mut(&port_id)
            .expect("the selected command retains the exact live OS port");
        let port_identity = port.id.clone();
        let write = port
            .write_owned_with_busy_snapshot(data, already_busy)
            .map_err(map_error)?;
        if write.suspended
            && let Some(pid) = current_pid
        {
            self.record_busy_suspend(pid, port_identity);
        }
        Ok(crate::ResidentPortCommandAdmission::Write(write))
    }

    /// Resolve the original canonical UDP reply route without a provider lookup.
    #[doc(hidden)]
    pub fn classic_datagram_delivery_route(
        &self,
        port: &DreamPort,
    ) -> Result<
        Option<Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>>,
        PortIdentityError,
    > {
        let id = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&id) {
            Some(ClassicPortSeat::Live { resource, .. }) => resource.datagram_delivery_route(),
            _ => None,
        })
    }

    /// Prepare the original canonical UDP command without a host effect.
    /// This borrows only the table's same-resource Live seat. The caller must
    /// decode and qualify the reference, admit its reply notice and activity,
    /// and retain the original bytes across every pre-effect refusal.
    ///
    /// # Errors
    /// Returns the original command with a scalar refusal before any effect.
    #[doc(hidden)]
    pub fn prepare_classic_datagram_command_owned(
        &self,
        port: &DreamPort,
        data: Vec<u8>,
    ) -> Result<
        dreamvm_bif_inet::PreparedClassicUdpCommand,
        (crate::ResidentPortCommandError, Vec<u8>),
    > {
        let id = match self.require_local_port(port) {
            Ok(id) => id,
            Err(_) => return Err((crate::ResidentPortCommandError::Badarg, data)),
        };
        let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) else {
            return Err((crate::ResidentPortCommandError::Badarg, data));
        };
        dreamvm_bif_inet::prepare_classic_udp_command(resource, data)
            .map_err(|data| (crate::ResidentPortCommandError::Badarg, data))
    }

    /// Prepare the exact classic callback input from its original qualified
    /// iodata. UDP uses flat bytes; TCP preserves the actual outputv windows.
    /// Pending and unrelated driver rows never enter this callback source.
    ///
    /// # Errors
    /// Returns semantic or storage refusal before any callback effect. The
    /// Home caller retains the same original owned source for retry.
    #[doc(hidden)]
    pub fn prepare_classic_driver_command_owned(
        &self,
        port: &DreamPort,
        data: dreamvm_term::OwnedTerm,
    ) -> Result<dreamvm_bif_inet::PreparedClassicDriverCommand, crate::ResidentPortCallError> {
        use crate::ResidentPortCallError as Error;
        let id = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&id) else {
            return Err(Error::Badarg);
        };
        let source = resource.as_resource_ref();
        if resource.datagram_delivery_route().is_some() {
            let bytes = crate::decode_owned_port_iodata(data)?;
            dreamvm_bif_inet::prepare_classic_udp_command(resource, bytes)
                .map(dreamvm_bif_inet::PreparedClassicDriverCommand::from)
                .map_err(|_| Error::Badarg)
        } else {
            let vector = crate::decode_owned_port_output_vector(data)?;
            dreamvm_bif_inet::prepare_classic_tcp_command(&source, vector.bytes, vector.windows)
                .map(dreamvm_bif_inet::PreparedClassicDriverCommand::from)
                .map_err(|_| Error::Badarg)
        }
    }

    /// Borrow the original same-VM callback notice route for any classic driver.
    #[doc(hidden)]
    pub fn classic_driver_delivery_route(
        &self,
        port: &DreamPort,
    ) -> Result<
        Option<Arc<dreamvm_resources::socket_delivery::SocketDeliveryRegistry>>,
        PortIdentityError,
    > {
        let id = self.require_local_port(port)?;
        Ok(match self.classic_ports.get(&id) {
            Some(ClassicPortSeat::Live { resource, .. }) => Some(resource.delivery_registry()),
            _ => None,
        })
    }

    /// Qualify a genuine flat output callback before traversing original iodata.
    /// Linked inet rows have no such callback.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_flat_command_callback_available(&self, port: &DreamPort) -> bool {
        let Ok(id) = self.require_local_port(port) else {
            return false;
        };
        self.ports.contains_key(&id)
            || self.ram_files.contains_key(&id)
            || self.ip_tracers.contains_key(&id)
    }

    /// Admit the original flat command without entering its output callback.
    /// RAM/IP driver decoding remains after RECEIVE. OS preserves its original
    /// busy snapshot and dormant worker; `None` is the nosuspend busy result.
    ///
    /// # Errors
    /// Returns typed refusal before any driver effect. The caller retains the
    /// original flat bytes and arbitrary owned input for retry.
    ///
    /// # Panics
    /// Panics if the exact OS-only admission returns a different driver kind.
    #[doc(hidden)]
    pub fn prepare_flat_port_command(
        &mut self,
        port: &DreamPort,
        bytes: &[u8],
        policy: crate::ResidentPortCommandPolicy,
        bang: bool,
    ) -> Result<Option<SelectedFlatPortCommandDriver>, crate::ResidentPortCommandError> {
        use crate::ResidentPortCommandError as Error;
        let id = self.require_local_port(port).map_err(|_| Error::Badarg)?;
        if policy.force {
            return Err(Error::Notsup);
        }
        if self.ram_files.contains_key(&id) {
            return Ok(Some(SelectedFlatPortCommandDriver::Ram));
        }
        if self.ip_tracers.contains_key(&id)
            || self.ports.get(&id).is_some_and(|p| p.is_file_tracer())
        {
            return Ok(Some(SelectedFlatPortCommandDriver::Tracer));
        }
        let Some(port_object) = self.ports.get(&id) else {
            return Err(Error::Badarg);
        };
        let already_busy = port_object.selected_busy_snapshot();
        if policy.nosuspend && already_busy {
            return Ok(None);
        }
        let mut commands = Vec::new();
        commands
            .try_reserve_exact(1)
            .map_err(|_| Error::SystemLimit)?;
        let mut owned = Vec::new();
        owned
            .try_reserve_exact(bytes.len())
            .map_err(|_| Error::SystemLimit)?;
        owned.extend_from_slice(bytes);
        if bang && !already_busy {
            let write = port_object
                .prepare_selected_trace_write(owned)
                .map_err(|(error, _)| match error {
                    crate::SelectedPortWriteError::Badarg => Error::Badarg,
                    crate::SelectedPortWriteError::SystemLimit => Error::SystemLimit,
                })?;
            commands.push(PreparedOwnedPortCommand {
                port: port.clone(),
                attributed: dreamvm_resources::async_bif::current_pid(),
                suspended: false,
                write: PreparedOwnedPortWrite::Accepted(write),
            });
            return Ok(Some(SelectedFlatPortCommandDriver::Os(commands)));
        }

        match self.prepare_os_command_with_busy_snapshot(port, owned, already_busy)? {
            SelectedPortCommandPreparation::Busy => Ok(None),
            SelectedPortCommandPreparation::Prepared(command) => {
                commands.push(command.into_owned());
                Ok(Some(SelectedFlatPortCommandDriver::Os(commands)))
            }
            SelectedPortCommandPreparation::Tracer(_) => {
                unreachable!("the exact Home table admitted an OS command")
            }
        }
    }

    /// Prepare one selected command without queue, driver, or accounting work.
    ///
    /// OS workers wait on a private start latch until the lexical trap and
    /// continuation are installed. RAM-file bytes return to the upper frame so
    /// it can enter the driver's borrowing transaction in that same frame.
    #[doc(hidden)]
    pub fn prepare_port_command_owned(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        policy: crate::ResidentPortCommandPolicy,
    ) -> Result<SelectedPortCommandPreparation<'_>, crate::ResidentPortCommandError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if policy.force {
            return Err(crate::ResidentPortCommandError::Notsup);
        }
        if self.ram_files.contains_key(&port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        if let Some((tracer, _, _, _)) = self.ip_tracers.get_mut(&port_id) {
            let payload_len = data.len();
            let frame = tracer
                .prepare_output(data)
                .map_err(|_| crate::ResidentPortCommandError::SystemLimit)?;
            let profile_activity = self
                .profile_activity
                .reserve(port.clone(), Arc::clone(&tracer.profile_active_workers))
                .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
            return Ok(SelectedPortCommandPreparation::Tracer(
                PreparedPortTracerCommand {
                    port_id,
                    frame: PreparedTracerFrame::Ip(frame),
                    profile_activity,
                    payload_len,
                },
            ));
        }
        if let Some(file) = self.ports.get(&port_id).filter(|p| p.is_file_tracer()) {
            if !file.file_tracer_is_live() || u32::try_from(data.len()).is_err() {
                return Err(crate::ResidentPortCommandError::Badarg);
            }
            let payload_len = data.len();
            let profile_activity = self
                .profile_activity
                .reserve(port.clone(), file.profile_active_workers())
                .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
            return Ok(SelectedPortCommandPreparation::Tracer(
                PreparedPortTracerCommand {
                    port_id,
                    frame: PreparedTracerFrame::File(data),
                    profile_activity,
                    payload_len,
                },
            ));
        }
        let Some(os_port) = self.ports.get(&port_id) else {
            return Err(crate::ResidentPortCommandError::Badarg);
        };
        let already_busy = os_port.selected_busy_snapshot();
        if policy.nosuspend && already_busy {
            return Ok(SelectedPortCommandPreparation::Busy);
        }
        self.prepare_os_command_with_busy_snapshot(port, data, already_busy)
    }

    fn prepare_os_command_with_busy_snapshot(
        &mut self,
        port: &DreamPort,
        data: Vec<u8>,
        already_busy: bool,
    ) -> Result<SelectedPortCommandPreparation<'_>, crate::ResidentPortCommandError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        let attributed = dreamvm_resources::async_bif::current_pid();
        if already_busy {
            self.reserve_selected_busy_suspend(attributed.is_some())
                .map_err(|error| match error {
                    crate::SelectedPortWriteError::Badarg => {
                        crate::ResidentPortCommandError::Badarg
                    }
                    crate::SelectedPortWriteError::SystemLimit => {
                        crate::ResidentPortCommandError::SystemLimit
                    }
                })?;
        }
        let write = self
            .ports
            .get(&port_id)
            .expect("the selected command retains the exact OS port")
            .prepare_owned_with_busy_snapshot(data, already_busy)
            .map_err(|error| match error {
                crate::SelectedPortWriteError::Badarg => crate::ResidentPortCommandError::Badarg,
                crate::SelectedPortWriteError::SystemLimit => {
                    crate::ResidentPortCommandError::SystemLimit
                }
            })?;
        Ok(SelectedPortCommandPreparation::Prepared(
            PreparedPortCommand {
                table: self,
                port: port.clone(),
                attributed,
                suspended: already_busy,
                write,
            },
        ))
    }

    /// Lend the existing table's closed trace-publication capability.
    #[doc(hidden)]
    pub fn trace_commit_authority(&mut self) -> SelectedTracePortCommit<'_> {
        SelectedTracePortCommit { table: self }
    }

    /// Prepare one RAM-file command without changing file or table state.
    ///
    /// `Ok(None)` means the exact live target is not a RAM-file port. A
    /// returned guard borrows the table until its allocation-free commit, so
    /// the driver and prepared file state remain unchanged. Its restricted
    /// trace capability can publish preceding events without mutating the file.
    #[doc(hidden)]
    pub fn prepare_ram_file_command<'table, 'command>(
        &'table mut self,
        port: &DreamPort,
        data: &'command [u8],
    ) -> Result<Option<PreparedPortRamCommand<'table, 'command>>, crate::ResidentPortCommandError>
    {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortCommandError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortCommandError::Badarg);
        }
        let io_accounting = Arc::clone(&self.io_accounting);
        let pending_messages = Arc::clone(&self.pending_messages);
        let Some((file, _, _)) = self.ram_files.get_mut(&port_id) else {
            return Ok(None);
        };
        let active_workers = Arc::clone(&file.profile_active_workers);
        let command = file.prepare_command(data).map_err(
            |crate::ram_file::RamFilePrepareError::Storage| {
                crate::ResidentPortCommandError::SystemLimit
            },
        )?;
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), active_workers)
            .map_err(|()| crate::ResidentPortCommandError::SystemLimit)?;
        Ok(Some(PreparedPortRamCommand {
            table: self,
            port_id,
            command,
            profile_activity,
            io_accounting,
            pending_messages,
            payload_len: data.len(),
        }))
    }

    /// Admit raw TCP shutdown at the exact original canonical Live row.
    ///
    /// # Errors
    /// Storage or unjoined deferred-output refusal preserves the original call.
    #[doc(hidden)]
    pub fn prepare_classic_control_shutdown(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicShutdownControl>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_shutdown(operation, data, self.home)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Admit raw SETOPTS from the original canonical classic Live resource.
    #[doc(hidden)]
    pub fn prepare_classic_control_setopts(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicSetoptsControl>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_setopts(operation, data)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Prepare query bytes from the original canonical classic Live row.
    /// No placeholder inet driver or derived weak lookup participates.
    #[doc(hidden)]
    pub fn prepare_classic_control_query(
        &self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<
        Option<dreamvm_bif_inet::PreparedClassicControlQuery>,
        crate::ResidentPortControlError,
    > {
        let key = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(key) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        match self.classic_ports.get(&key) {
            Some(ClassicPortSeat::Live {
                port: current,
                resource,
                ..
            }) if current == port => resource
                .prepare_control_query(operation, data)
                .map_err(|()| crate::ResidentPortControlError::SystemLimit),
            _ => Ok(None),
        }
    }

    /// Prepare a linked inet control reply without publishing socket state.
    ///
    /// `Ok(None)` means the port belongs to another driver. An inet command
    /// whose protocol is pending returns `Badarg`; this remains an explicit
    /// integration dependency for the full `prim_inet` protocol. The initial
    /// cut covers `INET_REQ_OPEN` and descriptor-local fixed-width SETOPTS
    /// and GETOPTS records.
    #[doc(hidden)]
    pub fn prepare_inet_driver_control(
        &mut self,
        port: &DreamPort,
        operation: u32,
        data: &[u8],
    ) -> Result<Option<PreparedInetPortControl<'_>>, crate::ResidentPortControlError> {
        const INET_CONTROL_MAGIC: u32 = 0x03f1_a300;
        const INET_REQ_OPEN: u32 = 1;
        const INET_REQ_NAME: u32 = 5;
        const INET_REQ_SETOPTS: u32 = 7;
        const INET_REQ_GETOPTS: u32 = 8;
        const INET_REQ_GETFD: u32 = 14;
        const INET_REQ_GETTYPE: u32 = 15;
        const INET_REQ_GETSTATUS: u32 = 16;

        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        let Some((driver, _, owner, ..)) = self.inet_drivers.get_mut(&port_id) else {
            return Ok(None);
        };
        let active_workers = driver.profile_active_workers();
        let owner = owner.clone();
        let kind = if driver.protocol() == dreamvm_bif_inet::InetDriverProtocol::Udp {
            dreamvm_resources::socket_delivery::SocketKind::Udp
        } else {
            dreamvm_resources::socket_delivery::SocketKind::Tcp
        };
        let command = operation.checked_sub(INET_CONTROL_MAGIC);
        let prepared = match command {
            Some(INET_REQ_GETSTATUS) => {
                let reply = driver.local_status_reply();
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(&reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETFD) => {
                let fd_reply = driver.local_fd_reply();
                let reply: &[u8] = fd_reply
                    .as_ref()
                    .map_or(b"\0einval", |reply| reply.as_slice());
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETTYPE) => {
                let type_reply = driver.local_type_reply();
                let reply: &[u8] = match &type_reply {
                    Some(reply) => reply,
                    None => b"\0einval",
                };
                let mut owned = Vec::new();
                owned
                    .try_reserve_exact(reply.len())
                    .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                owned.extend_from_slice(reply);
                Ok(Some(PreparedInetPortControl {
                    reply: owned,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_NAME) => {
                let reply = match driver.local_name_reply() {
                    Ok(reply) => reply,
                    Err(InetDriverNameError::Unopened) => {
                        let mut reply = Vec::new();
                        reply
                            .try_reserve_exact(1 + b"ebadf".len())
                            .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                        reply.push(0);
                        reply.extend_from_slice(b"ebadf");
                        reply
                    }
                    Err(InetDriverNameError::Host(error)) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Host(error)))?
                    }
                    Err(InetDriverNameError::Invalid) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Invalid))?
                    }
                    Err(InetDriverNameError::Storage) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_GETOPTS) => {
                let reply = match driver.local_getopts(data) {
                    Ok(reply) => reply,
                    Err(InetDriverGetoptsError::Invalid) => {
                        selected_inet_control_reply(Some(InetDriverOpenError::Invalid))?
                    }
                    Err(InetDriverGetoptsError::Unsupported) => {
                        return Err(crate::ResidentPortControlError::Badarg);
                    }
                    Err(InetDriverGetoptsError::Storage) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                };
                Ok(Some(PreparedInetPortControl {
                    reply,
                    effect: PreparedInetPortControlEffect::None,
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_SETOPTS) => {
                let options = driver
                    .prepare_local_setopts(data)
                    .map_err(|_| crate::ResidentPortControlError::Badarg)?;
                let mut notices = Vec::new();
                let count = options.passive_notices();
                if count != 0 {
                    let deliveries = dreamvm_resources::socket_delivery::current_registry()
                        .filter(|route| route.accepts_owner(&owner))
                        .ok_or(crate::ResidentPortControlError::Badarg)?;
                    notices
                        .try_reserve_exact(count)
                        .map_err(|_| crate::ResidentPortControlError::SystemLimit)?;
                    for _ in 0..count {
                        notices.push(
                            deliveries
                                .prepare_passive_notice(owner.clone(), port.clone(), kind)
                                .map_err(|_| crate::ResidentPortControlError::SystemLimit)?,
                        );
                    }
                }
                let error = (!options.accepted()).then_some(InetDriverOpenError::Invalid);
                Ok(Some(PreparedInetPortControl {
                    reply: selected_inet_control_reply(error)?,
                    effect: PreparedInetPortControlEffect::Setopts { options, notices },
                    profile_activity: None,
                }))
            }
            Some(INET_REQ_OPEN) => {
                let (open, error) = match driver.prepare_open(data) {
                    Ok(open) => (Some(open), None),
                    Err(InetDriverOpenError::ResourceLimit) => {
                        return Err(crate::ResidentPortControlError::SystemLimit);
                    }
                    Err(error) => (None, Some(error)),
                };
                Ok(Some(PreparedInetPortControl {
                    reply: selected_inet_control_reply(error)?,
                    effect: open.map_or(
                        PreparedInetPortControlEffect::None,
                        PreparedInetPortControlEffect::Open,
                    ),
                    profile_activity: None,
                }))
            }
            _ => Err(crate::ResidentPortControlError::Badarg),
        }?;
        let mut prepared = prepared.expect("one supported inet control has a prepared reply");
        let activity = self
            .profile_activity
            .reserve(port.clone(), active_workers)
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        prepared.profile_activity = Some(activity);
        Ok(Some(prepared))
    }

    /// Parse one linked inet bind request without mutating the host socket.
    ///
    /// `None` means a live non-inet port. The inner error is an OTP private
    /// control reply, not a process exception; callers may encode it through
    /// [`selected_inet_bind_reply`] without admitting a host effect.
    #[doc(hidden)]
    pub fn prepare_inet_bind_request(
        &self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<
        Option<Result<InetDriverBindRequest, InetDriverBindError>>,
        crate::ResidentPortControlError,
    > {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get(&port_id)
            .map(|(driver, ..)| driver.prepare_bind_request(data)))
    }

    /// Reserve both runnable-port edges for a BIND or LISTEN callback.
    ///
    /// The scheduler calls this only after the private request parser finds a
    /// live inet driver. The token has no table borrow, so the admitted host
    /// effect can borrow the same slot before the token commits and drops.
    #[doc(hidden)]
    pub fn prepare_inet_driver_callback_activity(
        &self,
        port: &DreamPort,
    ) -> Result<Option<PreparedInetPortActivity>, crate::ResidentPortControlError> {
        let id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        let Some((driver, ..)) = self.inet_drivers.get(&id) else {
            return Ok(None);
        };
        let profile_activity = self
            .profile_activity
            .reserve(port.clone(), driver.profile_active_workers())
            .map_err(|()| crate::ResidentPortControlError::SystemLimit)?;
        Ok(Some(PreparedInetPortActivity { profile_activity }))
    }

    /// Run one source-free bind request after the scheduler admits a one-shot
    /// terminal, retaining the returned result for destination retries.
    ///
    /// `None` is a live non-inet port. A stale socket generation never runs
    /// the host syscall and is reported separately from OTP's private bind
    /// errors. This method must not be called again for a `Finished` result.
    #[doc(hidden)]
    pub fn bind_inet_driver_after_admission(
        &mut self,
        port: &DreamPort,
        request: &InetDriverBindRequest,
    ) -> Result<Option<InetDriverBindEffectResult>, crate::ResidentPortControlError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get_mut(&port_id)
            .map(|(driver, ..)| driver.bind_after_admission(request)))
    }

    /// Parse one linked TCP LISTEN backlog without touching the socket.
    ///
    /// `None` is a live non-inet port. The inner error is an OTP private
    /// control reply, including `exbadport` for a UDP linked driver.
    #[doc(hidden)]
    pub fn prepare_inet_listen_request(
        &self,
        port: &DreamPort,
        data: &[u8],
    ) -> Result<
        Option<Result<InetDriverListenRequest, InetDriverListenError>>,
        crate::ResidentPortControlError,
    > {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get(&port_id)
            .map(|(driver, ..)| driver.prepare_listen_request(data)))
    }

    /// Run one source-free LISTEN request after the scheduler admits its trap.
    ///
    /// `None` is a live non-inet port. The caller must save the exact
    /// `Finished` result for destination retries, never invoking this twice.
    #[doc(hidden)]
    pub fn listen_inet_driver_after_admission(
        &mut self,
        port: &DreamPort,
        request: &InetDriverListenRequest,
    ) -> Result<Option<InetDriverListenEffectResult>, crate::ResidentPortControlError> {
        let port_id = self
            .require_local_port(port)
            .map_err(|_| crate::ResidentPortControlError::Badarg)?;
        if !self.port_exists(port_id) {
            return Err(crate::ResidentPortControlError::Badarg);
        }
        Ok(self
            .inet_drivers
            .get_mut(&port_id)
            .map(|(driver, ..)| driver.listen_after_admission(request)))
    }

    /// Reserve the one possible selected busy-suspend record before writing.
    fn reserve_selected_busy_suspend(
        &mut self,
        attributed: bool,
    ) -> Result<(), crate::SelectedPortWriteError> {
        if !attributed {
            return Ok(());
        }
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_busy_suspend_reservation) {
            return Err(crate::SelectedPortWriteError::SystemLimit);
        }
        self.busy_suspends
            .try_reserve(1)
            .map_err(|_| crate::SelectedPortWriteError::SystemLimit)
    }

    fn record_busy_suspend(&mut self, pid: DreamPid, port: DreamPort) {
        self.busy_suspends.push_back(SelectedBusyPortSuspend {
            source: (pid, port),
            recipients: None,
            delivered: 0,
        });
    }

    fn owner_linked_key(&self, id: u64) -> bool {
        let Some(port) = self.id_gen.selected_port_identity(id) else {
            return false;
        };
        self.owner_snapshot(&port)
            .ok()
            .flatten()
            .is_some_and(|owner| self.id_gen.selected_port_linked_to(id, &owner))
    }

    /// Whether the current controlling owner has an actual port link.
    /// Other endpoints may remain linked after `port_connect/2`; use
    /// `linked_processes` for the complete cohort.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn owner_linked(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(port)?;
        Ok(self
            .owner_snapshot(port)?
            .is_some_and(|owner| self.id_gen.selected_port_linked_to(id, &owner)))
    }

    /// Remove the current controlling owner endpoint from the port link cohort.
    ///
    /// Idempotent, and defined for a port this table no longer holds: OTP's
    /// `bif.c::unlink_1` port arm returns `true` whether or not a link was
    /// there to remove.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn drop_owner_link(&mut self, port: &DreamPort) -> Result<(), PortIdentityError> {
        let id = self.require_local_port(port)?;
        if let Some(owner) = self.owner_snapshot(port)? {
            self.id_gen.unlink_selected_port(id, &owner);
        }
        Ok(())
    }

    /// Reserve one endpoint in the original Live row without changing ownership.
    ///
    /// A missing local Port returns `None`; identity and storage refusals remain
    /// distinct and leave the original graph untouched.
    #[doc(hidden)]
    pub fn prepare_port_link(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
    ) -> Result<Option<PreparedPortLink<'_>>, PortIdentityError> {
        let id = self.require_local_port(port)?;
        self.require_local_pid(caller)?;
        if !self.port_exists(id) {
            return Ok(None);
        }
        let link = self.id_gen.prepare_selected_port_link(id, port, caller)?;
        Ok(Some(PreparedPortLink { table: self, link }))
    }

    /// Reserve an exact selected owner-link removal before terminal
    /// publication.
    ///
    /// A dead port or an absent caller endpoint prepares an allocation-free
    /// no-op, matching OTP's idempotent `unlink(Port)` result.
    #[doc(hidden)]
    pub fn prepare_port_unlink(
        &mut self,
        port: &DreamPort,
        caller: &DreamPid,
    ) -> Result<PreparedPortUnlink<'_>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(caller)?;
        let remove =
            self.port_exists(port_id) && self.id_gen.selected_port_linked_to(port_id, caller);
        if remove {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_owner_unlink_reservation) {
                return Err(PortIdentityError::Storage);
            }
        }
        let profile_activity = if remove {
            Some(
                self.profile_activity
                    .reserve(
                        port.clone(),
                        self.selected_profile_workers_for_port(port_id),
                    )
                    .map_err(|()| PortIdentityError::Storage)?,
            )
        } else {
            None
        };
        Ok(PreparedPortUnlink {
            table: self,
            port_id,
            remove,
            caller: caller.clone(),
            profile_activity,
        })
    }

    /// Close one selected port while preserving its displaced data source.
    ///
    /// The caller retires `SelectedClosedPort::into_parts().2` only after the
    /// port-table borrow and every destination publication authority have been
    /// restored. OS descriptor work uses its original admitting runtime, which
    /// must remain alive through scheduler teardown; no runtime enter guard is
    /// required on this thread.
    #[doc(hidden)]
    pub fn close_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<Option<SelectedClosedPort>, PortIdentityError> {
        self.close_port_with_owned_reason(port, &normal_owned_down_reason())
    }

    /// Close a selected port while retaining one immutable monitor reason.
    ///
    /// Every monitor receives a clone of the same immutable owner. No term is
    /// rebuilt or detached after the exiting process retires.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn close_port_with_owned_reason(
        &mut self,
        port: &DreamPort,
        reason: &OwnedTerm,
    ) -> Result<Option<SelectedClosedPort>, PortIdentityError> {
        let Some(prepared) = self.prepare_port_close(port)? else {
            return Ok(None);
        };
        Ok(Some(prepared.commit(reason).0))
    }

    /// Consume one selected allocation-complete close authority.
    ///
    /// The selected preparation and commit run synchronously under the sole
    /// mutable port table. The live entry therefore cannot change between
    /// them, and every monitor-DOWN append fits the capacity reserved by the
    /// preparation.
    #[doc(hidden)]
    fn commit_prepared_port_close(
        &mut self,
        port_identity: DreamPort,
        prepared_owner: DreamPid,
        reason: &OwnedTerm,
        mut accept_sources: Vec<ClassicAsyncAcceptState>,
    ) -> SelectedClosedPort {
        let port_id = self
            .require_local_port(&port_identity)
            .expect("a prepared selected close retains one local port");
        let port_data = self.port_data.remove(&port_id);
        if matches!(
            self.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Live { .. })
        ) {
            let Some(ClassicPortSeat::Live {
                port,
                resource,
                mut accepts,
            }) = self.classic_ports.remove(&port_id)
            else {
                unreachable!("selected classic close retains a live seat");
            };
            {
                self.installed_classic_accepts -= accepts.operations.len();
            }
            self.close_classic_accept_operations(&port, &mut accepts, &mut accept_sources);
            let live_close_observer =
                self.drain_monitors_to_downs_canonical(port_id, &port, reason);
            let close_incident = None;
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::ClassicAccepts(
                    accepts,
                    accept_sources,
                )),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port,
                owner: prepared_owner,
                port_data,
                classic_resource: Some(resource),
                close_incident,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((ram, id, owner)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Ram(ram)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((driver, id, owner, operation)) = self.inet_drivers.remove(&port_id) {
            let retired_future = self.close_linked_async_io(operation);
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Inet(driver, retired_future)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        if let Some((tracer, id, owner, name)) = self.ip_tracers.remove(&port_id) {
            let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &id, reason);
            debug_assert_eq!(owner, prepared_owner);
            return SelectedClosedPort {
                driver_retirement: Some(SelectedPortDriverRetirement::Ip(tracer, name)),
                live_close_observer,
                deferred_os_port: None,
                callbacks_pending: false,
                port: id,
                owner,
                port_data,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            };
        }
        let port = self
            .ports
            .remove(&port_id)
            .expect("a prepared selected close retains one live port");
        subtract_pending_messages(&self.pending_messages, port.pending_message_count());
        let live_close_observer = self.drain_monitors_to_downs_canonical(port_id, &port.id, reason);
        debug_assert_eq!(port.owner_pid, prepared_owner);
        SelectedClosedPort {
            driver_retirement: None,
            live_close_observer,
            port: port.id.clone(),
            owner: port.owner_pid.clone(),
            deferred_os_port: Some(port),
            callbacks_pending: false,
            port_data,
            classic_resource: None,
            close_incident: None,
            observer_incident: None,
            observer_activity: None,
        }
    }

    /// Exercise physical component shutdown without a result or DOWN cohort.
    /// Production callers preadmit trace retirement around each original seat.
    #[cfg(test)]
    fn shutdown_close_ports_for_owner(
        &mut self,
        owner: &DreamPid,
        mut retire: impl FnMut(SelectedPortShutdown),
    ) -> Result<Option<Box<dyn std::any::Any + Send>>, PortIdentityError> {
        self.require_local_pid(owner)?;
        let mut incident = None;
        while let Some(port) = self.shutdown_next_port(Some(owner))? {
            let closed = self.shutdown_take_port(&port)?;
            #[cfg(any(test, feature = "fault-inject"))]
            if std::mem::take(&mut self.fail_next_shutdown_port_close) {
                Self::retain_first_incident(
                    &mut incident,
                    std::panic::catch_unwind(|| {
                        panic!("injected selected shutdown post-close failure")
                    }),
                );
            }
            Self::retain_first_incident(
                &mut incident,
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| retire(closed))),
            );
        }
        Ok(incident)
    }

    /// Borrow the next actual shutdown seat without changing it or opening a
    /// resource locator. None selects the complete original local table.
    ///
    /// # Errors
    /// Returns a foreign owner refusal before observing any seat.
    #[doc(hidden)]
    pub fn shutdown_next_port(
        &self,
        owner: Option<&DreamPid>,
    ) -> Result<Option<DreamPort>, PortIdentityError> {
        if let Some(owner) = owner {
            self.require_local_pid(owner)?;
        }
        let matches = |actual: &DreamPid| owner.is_none_or(|owner| owner == actual);
        if let Some(port) = self.ports.values().find(|port| matches(&port.owner_pid)) {
            return Ok(Some(port.id.clone()));
        }
        if let Some((_, port, ..)) = self
            .ram_files
            .values()
            .find(|(_, _, actual, ..)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        if let Some((_, port, ..)) = self
            .inet_drivers
            .values()
            .find(|(_, _, actual, ..)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        if let Some((_, port, _, _)) = self
            .ip_tracers
            .values()
            .find(|(_, _, actual, _)| matches(actual))
        {
            return Ok(Some(port.clone()));
        }
        Ok(self.classic_ports.values().find_map(|seat| match seat {
            ClassicPortSeat::Live { port, resource, .. }
                if owner.is_none_or(|owner| resource.owner().as_ref() == Some(owner)) =>
            {
                Some(port.clone())
            }
            _ => None,
        }))
    }

    /// Withdraw the exact original shutdown seat and its Live row without
    /// observer callbacks, resource closure or DOWN publication. Pending accept
    /// source retirement storage is admitted before canonical withdrawal.
    /// The caller retains its trace guard from preadmission through withdrawal.
    ///
    /// # Errors
    /// Returns identity refusal before removal.
    ///
    /// # Panics
    /// Panics if the caller did not retain the same actual table seat.
    #[doc(hidden)]
    pub fn shutdown_take_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<SelectedPortShutdown, PortIdentityError> {
        let key = self.require_local_port(port)?;
        let mut accept_sources = self.prepare_classic_accept_close_sources(key)?;
        let mut closed = SelectedPortShutdown {
            callbacks_pending: true,
            live_close_observer: None,
            port: port.clone(),
            os_port: None,
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            },
        };
        if let Some(actual) = self.ports.get(&key) {
            assert_eq!(&actual.id, port, "shutdown retains the exact full Port");
            let actual = self.ports.remove(&key).expect("same original OS seat");
            subtract_pending_messages(&self.pending_messages, actual.pending_message_count());
            closed.os_port = Some(actual);
        } else if let Some((_, actual, _)) = self.ram_files.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (ram, _, _) = self.ram_files.remove(&key).expect("same original RAM seat");
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            closed.sources.driver_retirement = Some(SelectedPortDriverRetirement::Ram(ram));
        } else if let Some((_, actual, ..)) = self.inet_drivers.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (driver, _, _, operation) = self
                .inet_drivers
                .remove(&key)
                .expect("same original inet seat");
            let retired_future = self.close_linked_async_io(operation);
            closed.sources.driver_retirement =
                Some(SelectedPortDriverRetirement::Inet(driver, retired_future));
        } else if let Some((_, actual, _, _)) = self.ip_tracers.get(&key) {
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let (tracer, _, _, name) = self.ip_tracers.remove(&key).expect("same original IP seat");
            closed.sources.driver_retirement = Some(SelectedPortDriverRetirement::Ip(tracer, name));
        } else {
            let Some(ClassicPortSeat::Live { port: actual, .. }) = self.classic_ports.get(&key)
            else {
                panic!("shutdown retains the same original Live seat");
            };
            assert_eq!(actual, port, "shutdown retains the exact full Port");
            let Some(ClassicPortSeat::Live {
                resource,
                mut accepts,
                ..
            }) = self.classic_ports.remove(&key)
            else {
                unreachable!("same original classic seat");
            };
            {
                self.installed_classic_accepts -= accepts.operations.len();
            }
            self.close_classic_accept_operations(port, &mut accepts, &mut accept_sources);
            closed.sources.driver_retirement = Some(SelectedPortDriverRetirement::ClassicAccepts(
                accepts,
                accept_sources,
            ));
            closed.sources.classic_resource = Some(resource);
        }
        closed.sources.port_data = self.port_data.remove(&key);
        self.monitored_by.remove(&key);
        closed.live_close_observer = self.id_gen.withdraw_selected_port(key);
        Ok(closed)
    }

    /// Transfer port ownership to a new process (`port_connect/2`).
    ///
    /// Returns `true` if the port was found; `false` if not found.
    ///
    /// OTP: `erlang:port_connect/2` and `erts_port_connect`.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, or `PortIdentityError::NonLocalPid` if
    /// `new_owner` is not.
    pub fn connect_port(
        &mut self,
        port: &DreamPort,
        new_owner: DreamPid,
    ) -> Result<bool, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(&new_owner)?;
        if !self.port_exists(port_id) {
            return Ok(false);
        }
        let link = self
            .id_gen
            .prepare_selected_port_link(port_id, port, &new_owner)?;
        if let Some(port) = self.ports.get_mut(&port_id) {
            port.connect(new_owner);
            link.commit();
            return Ok(true);
        }
        if let Some((_, _, owner)) = self.ram_files.get_mut(&port_id) {
            *owner = new_owner;
            link.commit();
            return Ok(true);
        }

        if let Some((_, _, owner, ..)) = self.inet_drivers.get_mut(&port_id) {
            *owner = new_owner;
            link.commit();
            return Ok(true);
        }
        if let Some((_, _, owner, _)) = self.ip_tracers.get_mut(&port_id) {
            *owner = new_owner;
            link.commit();
            return Ok(true);
        }
        if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&port_id) {
            if !resource.connect_owner(&new_owner) {
                return Ok(false);
            }
            link.commit();
            return Ok(true);
        }
        Ok(false)
    }

    fn selected_profile_workers_for_port(&self, port_id: u64) -> Arc<AtomicUsize> {
        if let Some(port) = self.ports.get(&port_id) {
            return port.profile_active_workers();
        }
        if let Some((file, _, _)) = self.ram_files.get(&port_id) {
            return Arc::clone(&file.profile_active_workers);
        }
        if let Some((driver, ..)) = self.inet_drivers.get(&port_id) {
            return driver.profile_active_workers();
        }
        if let Some((tracer, _, _, _)) = self.ip_tracers.get(&port_id) {
            return Arc::clone(&tracer.profile_active_workers);
        }
        if let Some(ClassicPortSeat::Live { resource, .. }) = self.classic_ports.get(&port_id) {
            return resource
                .activity_source()
                .expect("a published classic seat retains its original activity source")
                .active_workers();
        }
        unreachable!("one live selected Port keeps one driver slot")
    }

    /// Validate and retain one selected ownership transfer through commit.
    #[doc(hidden)]
    pub fn prepare_port_connect(
        &mut self,
        port: &DreamPort,
        new_owner: DreamPid,
    ) -> Result<Option<PreparedPortConnect>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(&new_owner)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        let old_owner = self
            .owner_snapshot(port)?
            .expect("a prepared connect retains one live owner");
        let link = self
            .id_gen
            .prepare_selected_port_link(port_id, port, &new_owner)?;
        let profile_activity = self
            .profile_activity
            .reserve(
                port.clone(),
                self.selected_profile_workers_for_port(port_id),
            )
            .map_err(|()| PortIdentityError::Storage)?;
        let target_source = match self.classic_ports.get(&port_id) {
            Some(ClassicPortSeat::Live { resource, .. }) => Some(
                resource
                    .prepare_target_connect()
                    .ok_or(PortIdentityError::NonLocalPort)?,
            ),
            _ => None,
        };
        Ok(Some(PreparedPortConnect {
            port_id,
            port: port.clone(),
            old_owner,
            new_owner,
            deliver_connected: false,
            delivery_credit: None,
            link: Some(link),
            target_source,
            target_profiled: None,
            profile_activity,
        }))
    }

    fn reserve_pending_port_delivery_capacity(
        &mut self,
        additional: usize,
    ) -> Result<(), PortIdentityError> {
        // Concurrent cancellation can only reduce outstanding credits. New
        // credit admission and every FIFO append stay on this table owner.
        let required = self
            .pending_port_delivery_credits
            .load(Ordering::Acquire)
            .checked_add(additional)
            .ok_or(PortIdentityError::Storage)?;
        self.pending_port_deliveries
            .try_reserve(required)
            .map_err(|_| PortIdentityError::Storage)
    }

    /// Prepare a bang-op ownership transfer and its old-owner acknowledgement.
    #[doc(hidden)]
    pub fn prepare_port_bang_connect(
        &mut self,
        port: &DreamPort,
        connected: &DreamPid,
        new_owner: DreamPid,
    ) -> Result<Option<PreparedPortConnect>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(connected)?;
        self.require_local_pid(&new_owner)?;
        let Some(old_owner) = self.owner_snapshot(port)? else {
            return Ok(None);
        };
        if &old_owner != connected {
            return Ok(None);
        }
        self.reserve_pending_port_delivery_capacity(1)?;
        let profile_activity = self
            .profile_activity
            .reserve(
                port.clone(),
                self.selected_profile_workers_for_port(port_id),
            )
            .map_err(|()| PortIdentityError::Storage)?;
        let target_source = match self.classic_ports.get(&port_id) {
            Some(ClassicPortSeat::Live { resource, .. }) => Some(
                resource
                    .prepare_target_connect()
                    .ok_or(PortIdentityError::NonLocalPort)?,
            ),
            _ => None,
        };
        let link = self
            .id_gen
            .prepare_selected_port_link(port_id, port, &new_owner)?;
        let reserved = self
            .pending_port_delivery_credits
            .fetch_add(1, Ordering::AcqRel);
        debug_assert!(
            self.pending_port_deliveries.len() + reserved < self.pending_port_deliveries.capacity()
        );
        let delivery_credit = PendingPortDeliveryCredit {
            reserved: Arc::clone(&self.pending_port_delivery_credits),
            armed: true,
        };
        Ok(Some(PreparedPortConnect {
            port_id,
            port: port.clone(),
            old_owner,
            new_owner,
            deliver_connected: true,
            delivery_credit: Some(delivery_credit),
            link: Some(link),
            target_source,
            target_profiled: None,
            profile_activity,
        }))
    }

    /// Stage a bounded selected host-delivery cohort and borrow its FIFO.
    ///
    /// Exact destination-queue capacity is reserved while every source still
    /// resides in its port receiver or ram-file reply queue. The method then
    /// withdraws no more than the censused cohort and appends it without
    /// further growth. A concurrent reader arrival remains in its receiver for
    /// the next call. Every withdrawn source then lives in the table's durable
    /// FIFO; dropping the returned guard leaves its uncommitted suffix there in
    /// exact order for retry.
    ///
    /// # Errors
    ///
    /// Returns [`PortIdentityError::Storage`] before withdrawing any new
    /// source when exact stable-FIFO capacity cannot be reserved.
    #[doc(hidden)]
    pub fn guard_port_deliveries(
        &mut self,
    ) -> Result<GuardedPortDeliveries<'_>, PortIdentityError> {
        let os_count = self.ports.values().try_fold(0_usize, |count, port| {
            count.checked_add(port.pending_message_count())
        });
        let ram_count = self
            .ram_files
            .values()
            .try_fold(0_usize, |count, (ram, _, _)| {
                count.checked_add(ram.pending_len())
            });
        let additional = os_count
            .and_then(|count| ram_count.and_then(|ram| count.checked_add(ram)))
            .ok_or(PortIdentityError::Storage)?;
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_delivery_reservation) {
            return Err(PortIdentityError::Storage);
        }
        self.reserve_pending_port_delivery_capacity(additional)?;

        for (port_id, port) in &mut self.ports {
            let census = port.pending_message_count();
            let mut staged = 0_usize;
            for _ in 0..census {
                let Ok(mut message) = port.messages.try_recv() else {
                    break;
                };
                if let PortMessage::ReadEpisode(episode) = &mut message {
                    episode.bind_accounting(
                        Arc::clone(&port.bytes_in),
                        Arc::clone(&self.io_accounting),
                    );
                }
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.id.clone(),
                        owner: port.owner_pid.clone(),
                        binary_mode: port.binary_mode,
                        owner_linked: self
                            .id_gen
                            .selected_port_linked_to(*port_id, &port.owner_pid),
                        message,
                    }));
                staged += 1;
            }
            subtract_pending_messages(&self.pending_messages, staged);
        }
        for (port_id, (ram, port, owner)) in &mut self.ram_files {
            let replies = ram.take_pending();
            let reply_count = replies.len();
            for reply in replies {
                let bytes = reply.head.len() + reply.binary_tail.as_ref().map_or(0, Vec::len);
                self.io_accounting.record_input(bytes);
                self.pending_port_deliveries
                    .push_back(SelectedPortDeliveryEntry::Driver(SelectedPortDelivery {
                        port: port.clone(),
                        owner: owner.clone(),
                        binary_mode: ram.binary_mode,
                        owner_linked: self.id_gen.selected_port_linked_to(*port_id, owner),
                        message: PortMessage::RamReply(reply),
                    }));
            }
            subtract_pending_messages(&self.pending_messages, reply_count);
        }
        Ok(GuardedPortDeliveries { table: self })
    }

    /// Prepare one callback step while its exact raw-read source stays owned.
    ///
    /// Storage refusal leaves both original framing and raw input unchanged.
    /// A missing local seat leaves the source untouched for cancellation.
    #[doc(hidden)]
    pub fn prepare_selected_read_episode(
        &mut self,
        source: &mut SelectedPortDelivery,
    ) -> Result<bool, PortIdentityError> {
        let id = self.require_local_port(&source.port)?;
        let Some(port) = self.ports.get_mut(&id) else {
            return Ok(false);
        };
        if port.id != source.port {
            return Ok(false);
        }
        if let PortMessage::ReadEpisode(episode) = &mut source.message {
            episode
                .prepare(&mut port.read_framing)
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(true)
    }

    /// Prepare the original FIFO front without withdrawing it on refusal.
    #[doc(hidden)]
    pub fn prepare_selected_read_episode_front(&mut self) -> Result<bool, PortIdentityError> {
        let Some(front) = self.selected_port_delivery_front() else {
            return Ok(false);
        };
        let id = self.require_local_port(&front.port)?;
        let front = self
            .pending_port_deliveries
            .front_mut()
            .and_then(SelectedPortDeliveryEntry::driver_mut)
            .expect("same original read front");
        let Some(port) = self.ports.get_mut(&id) else {
            return Ok(false);
        };
        if port.id != front.port {
            return Ok(false);
        }
        if let PortMessage::ReadEpisode(episode) = &mut front.message {
            episode
                .prepare(&mut port.read_framing)
                .map_err(|_| PortIdentityError::Storage)?;
        }
        Ok(true)
    }

    /// Stage the existing source census into its canonical FIFO without lending it.
    ///
    /// # Errors
    /// Returns source-preserving capacity refusal before withdrawal.
    #[doc(hidden)]
    pub fn stage_selected_port_deliveries(&mut self) -> Result<(), PortIdentityError> {
        self.guard_port_deliveries().map(|_| ())
    }

    /// Borrow the original FIFO front only for source preparation.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_port_delivery_front(&self) -> Option<&SelectedPortDelivery> {
        self.pending_port_deliveries
            .front()
            .and_then(SelectedPortDeliveryEntry::driver)
    }

    /// Borrow only the original callback source for admitted progress.
    #[doc(hidden)]
    pub fn selected_port_delivery_front_mut(&mut self) -> Option<&mut SelectedPortDelivery> {
        self.pending_port_deliveries
            .front_mut()
            .and_then(SelectedPortDeliveryEntry::driver_mut)
    }

    /// Withdraw the same front after its destination publication is accepted.
    #[doc(hidden)]
    #[must_use]
    pub fn take_selected_port_delivery_front(&mut self) -> Option<SelectedPortDelivery> {
        self.selected_port_delivery_front()?;
        match self.pending_port_deliveries.pop_front()? {
            SelectedPortDeliveryEntry::Driver(value) => Some(value),
            _ => unreachable!(),
        }
    }

    /// Canonically remove the exact installed natural-exit front.
    /// The result retains all displaced owners and callbacks for offloan finish.
    ///
    /// # Errors
    /// Returns the original identity or capacity refusal without withdrawal.
    ///
    /// # Panics
    /// Panics if a checked original front disappears under the exclusive table.
    #[doc(hidden)]
    pub fn commit_selected_natural_exit_front(
        &mut self,
    ) -> Result<Option<(SelectedPortDelivery, SelectedPortRemoval)>, PortIdentityError> {
        GuardedPortDeliveries { table: self }.commit_natural_exit_front()
    }

    /// Remove one naturally terminated selected port without dropping its
    /// opaque data source under table authority.
    ///
    /// Monitor-DOWN capacity is reserved before any mutation. The caller must
    /// retire the returned data owner under containment after restoring every
    /// scheduler publication authority.
    #[doc(hidden)]
    pub fn remove_port(
        &mut self,
        port: &DreamPort,
    ) -> Result<SelectedPortRemoval, PortIdentityError> {
        self.remove_port_with_reason(port, &normal_owned_down_reason())
    }

    fn remove_port_with_reason(
        &mut self,
        port: &DreamPort,
        reason: &OwnedTerm,
    ) -> Result<SelectedPortRemoval, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        let mut removal = SelectedPortRemoval {
            removed: false,
            callbacks_pending: false,
            sources: SelectedPortRetirement {
                driver_retirement: None,
                closing_name_route: None,
                port_data: None,
                classic_resource: None,
                close_incident: None,
                observer_incident: None,
                observer_activity: None,
            },
        };
        if matches!(
            self.classic_ports.get(&port_id),
            Some(ClassicPortSeat::Pending { .. })
        ) {
            return Ok(removal);
        }
        let down_count = self.monitored_by.get(&port_id).map_or(0, Vec::len);
        self.reserve_selected_monitor_downs(down_count)?;
        removal.sources.port_data = self.port_data.remove(&port_id);
        let driver = if let Some(port) = self.ports.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, port.pending_message_count());
            Some(SelectedPortDriverRetirement::Os(port))
        } else if let Some((ram, _, _)) = self.ram_files.remove(&port_id) {
            subtract_pending_messages(&self.pending_messages, ram.pending_len());
            Some(SelectedPortDriverRetirement::Ram(ram))
        } else if let Some((driver, _, _, operation)) = self.inet_drivers.remove(&port_id) {
            let retired_future = self.close_linked_async_io(operation);
            Some(SelectedPortDriverRetirement::Inet(driver, retired_future))
        } else if let Some((tracer, _, _, name)) = self.ip_tracers.remove(&port_id) {
            Some(SelectedPortDriverRetirement::Ip(tracer, name))
        } else {
            None
        };
        if let Some(driver) = driver {
            removal.sources.driver_retirement = Some(driver);
            removal.sources.closing_name_route =
                self.drain_monitors_to_downs_canonical(port_id, port, reason);
            removal.callbacks_pending = true;
            removal.removed = true;
        }
        Ok(removal)
    }

    /// `true` if the numeric ID names any live port (spawn, ram_file, or IP
    /// tracer): the set OTP's `data_lookup_port` resolves before reading or
    /// writing the per-port data slot. Used by [`Self::set_port_data`] /
    /// [`Self::get_port_data`] to distinguish "no data set" (return
    /// `undefined`) from "no such port" (`badarg`).
    fn port_exists(&self, port_id: u64) -> bool {
        let present = self.ports.contains_key(&port_id)
            || self.ram_files.contains_key(&port_id)
            || self.ip_tracers.contains_key(&port_id);

        present
            || self.inet_drivers.contains_key(&port_id)
            || matches!(
                self.classic_ports.get(&port_id),
                Some(ClassicPortSeat::Live { .. })
            )
    }

    /// `true` if the numeric ID names a live port. Public mirror of the
    /// private `port_exists` for the `erlang:monitor(port, _)` liveness check
    /// (a dead port handle takes the immediate-`noproc`-DOWN path).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn is_port_open(&self, port: &DreamPort) -> Result<bool, PortIdentityError> {
        Ok(self.port_exists(self.require_local_port(port)?))
    }

    /// Reserve one selected port-monitor target half while the port is live.
    ///
    /// The returned guard keeps the sole mutable table authority through the
    /// process-side origin preparation and commits the target half without
    /// allocation. A missing local port returns `Ok(None)` for the immediate
    /// `noproc` path.
    #[doc(hidden)]
    pub fn prepare_port_monitor(
        &mut self,
        port: &DreamPort,
        observer: &DreamPid,
        mref: &DreamRef,
    ) -> Result<Option<PreparedPortMonitor<'_>>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_pid(observer)?;
        self.require_local_ref(mref)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        #[cfg(test)]
        if std::mem::take(&mut self.fail_next_port_monitor_reservation) {
            return Err(PortIdentityError::Storage);
        }
        let new_cohort = if let Some(monitors) = self.monitored_by.get_mut(&port_id) {
            monitors
                .try_reserve_exact(1)
                .map_err(|_| PortIdentityError::Storage)?;
            None
        } else {
            self.monitored_by
                .try_reserve(1)
                .map_err(|_| PortIdentityError::Storage)?;
            let mut monitors = Vec::new();
            monitors
                .try_reserve_exact(1)
                .map_err(|_| PortIdentityError::Storage)?;
            Some(monitors)
        };
        Ok(Some(PreparedPortMonitor {
            table: self,
            port_id,
            new_cohort,
        }))
    }

    /// Reserve the absent-target DOWN selected by `monitor(port, Target)`.
    ///
    /// The exact table borrow prevents another notification from consuming
    /// the reserved deque capacity before the caller publishes its reference
    /// terminal. Commit then queues `noproc` without allocation.
    #[doc(hidden)]
    pub fn prepare_port_monitor_noproc(
        &mut self,
        observer: DreamPid,
        mref: DreamRef,
        object: PortDownObject,
    ) -> Result<PreparedPortMonitorNoproc<'_>, PortIdentityError> {
        self.require_local_pid(&observer)?;
        self.require_local_ref(&mref)?;
        self.reserve_selected_monitor_downs(1)?;
        Ok(PreparedPortMonitorNoproc {
            table: self,
            down: PortMonitorDown {
                owner_exit_receipt: None,
                observer,
                mref,
                object,
                reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("noproc")),
            },
        })
    }

    /// Prepare one selected port-monitor removal without changing either FIFO.
    ///
    /// `port` is present while the process still retains its origin half. A
    /// missing port selects a pending or already-delivered DOWN whose target
    /// half is gone. `flush` additionally retains the exact queued DOWN
    /// position. The guard keeps table authority until commit, so neither
    /// position can become stale and commit performs no allocation.
    #[doc(hidden)]
    pub fn prepare_port_demonitor(
        &mut self,
        port: Option<&DreamPort>,
        mref: &DreamRef,
        flush: bool,
    ) -> Result<PreparedPortDemonitor<'_>, PortIdentityError> {
        let port_id = match port {
            Some(port) => Some(self.require_local_port(port)?),
            None => None,
        };
        self.require_local_ref(mref)?;
        let monitor_position = port_id.and_then(|port_id| {
            self.monitored_by
                .get(&port_id)
                .and_then(|monitors| monitors.iter().position(|monitor| &monitor.mref == mref))
        });
        let pending_down_position = flush
            .then(|| {
                self.pending_monitor_downs
                    .iter()
                    .position(|down| &down.mref == mref)
            })
            .flatten();
        Ok(PreparedPortDemonitor {
            table: self,
            port_id,
            monitor_position,
            pending_down_position,
        })
    }

    /// Qualify both halves of an original Home demonitor before preparing
    /// removal. Another observer's reference never names this caller's entry.
    ///
    /// # Errors
    /// Returns the original domain refusal before changing monitor state.
    #[doc(hidden)]
    pub fn prepare_port_demonitor_for_observer(
        &mut self,
        port: &DreamPort,
        observer: &DreamPid,
        mref: &DreamRef,
        flush: bool,
    ) -> Result<PreparedPortDemonitor<'_>, PortIdentityError> {
        self.require_local_pid(observer)?;
        let mut prepared = self.prepare_port_demonitor(Some(port), mref, flush)?;
        if let (Some(id), Some(position)) = (prepared.port_id, prepared.monitor_position)
            && prepared
                .table
                .monitored_by
                .get(&id)
                .and_then(|monitors| monitors.get(position))
                .is_none_or(|monitor| &monitor.observer != observer)
        {
            prepared.monitor_position = None;
        }
        if let Some(position) = prepared.pending_down_position
            && prepared
                .table
                .pending_monitor_downs
                .get(position)
                .is_none_or(|down| &down.observer != observer)
        {
            prepared.pending_down_position = None;
        }
        Ok(prepared)
    }

    /// Whether one queued selected port-monitor DOWN has this exact ref.
    ///
    /// The query validates only scalar identity and leaves the source in its
    /// guarded FIFO for a later prepared demonitor or ordinary publication.
    #[doc(hidden)]
    pub fn has_pending_monitor_down(&self, mref: &DreamRef) -> Result<bool, PortIdentityError> {
        self.require_local_ref(mref)?;
        Ok(self
            .pending_monitor_downs
            .iter()
            .any(|down| &down.mref == mref))
    }

    /// Record a process's monitor on a live port (`erlang:monitor(port, _)`).
    ///
    /// Returns `true` if the port is open (the observer was recorded), `false`
    /// if the ID names no live port: the caller then delivers an immediate
    /// `noproc` DOWN instead of a lasting monitor, matching OTP's dead-target
    /// path (`erts_monitor` returning `am_noproc`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, `PortIdentityError::NonLocalPid` if
    /// `monitor.observer` is not, or `PortIdentityError::NonLocalRef` if
    /// `monitor.mref` is not.
    pub fn add_port_monitor(
        &mut self,
        port: &DreamPort,
        monitor: PortMonitor,
    ) -> Result<bool, PortIdentityError> {
        {
            let Some(prepared) =
                self.prepare_port_monitor(port, &monitor.observer, &monitor.mref)?
            else {
                return Ok(false);
            };
            prepared.commit(monitor);
            Ok(true)
        }
    }

    /// Remove one monitor ref from a port's observer set (`demonitor/1,2`).
    ///
    /// Returns the removed [`PortMonitor`] when the ref was an active monitor of
    /// that port, or `None` otherwise.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain, or `PortIdentityError::NonLocalRef` if
    /// `mref` is not.
    pub fn remove_port_monitor(
        &mut self,
        port: &DreamPort,
        mref: &DreamRef,
    ) -> Result<Option<PortMonitor>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        self.require_local_ref(mref)?;
        let Some(list) = self.monitored_by.get_mut(&port_id) else {
            return Ok(None);
        };
        let Some(pos) = list.iter().position(|m| &m.mref == mref) else {
            return Ok(None);
        };
        let removed = list.remove(pos);
        if list.is_empty() {
            self.monitored_by.remove(&port_id);
        }
        Ok(Some(removed))
    }

    /// The pids monitoring a port, in insertion order
    /// (`erlang:port_info(P, monitored_by)`).
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalPort` if `port` is not local to
    /// this table's identity domain.
    pub fn port_monitored_by(&self, port: &DreamPort) -> Result<Vec<DreamPid>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        let monitored = self
            .monitored_by
            .get(&port_id)
            .map_or(&[][..], Vec::as_slice);
        let mut observers = Vec::new();
        observers
            .try_reserve_exact(monitored.len())
            .map_err(|_| PortIdentityError::Storage)?;
        observers.extend(monitored.iter().map(|monitor| monitor.observer.clone()));
        Ok(observers)
    }

    /// Move every monitor on a terminating port into the pending-DOWN queue.
    ///
    /// Called by each port-removal path as the port dies. `port` is the port's
    /// VM-owned handle, used as the DOWN object for by-handle monitors; by-name
    /// monitors carry their own `{Name, Node}`. `reason` is the death reason
    /// that removal path carries; it is retained independently because the
    /// owner-exit path's process heap is dropped before the scheduler delivers
    /// the DOWN. The scheduler later drains
    /// [`Self::pending_monitor_downs`] and delivers the DOWNs.
    fn drain_monitors_to_downs_canonical(
        &mut self,
        port_id: u64,
        port: &DreamPort,
        reason: &RetainedPortMonitorReason,
    ) -> Option<crate::port_id::SelectedPortLiveRetirement> {
        let observer = self.id_gen.withdraw_selected_port(port_id);
        let Some(monitors) = self.monitored_by.remove(&port_id) else {
            return observer;
        };
        for m in monitors {
            let object = match m.name {
                Some(name) => PortDownObject::Name(name),
                None => PortDownObject::Handle(port.clone()),
            };
            self.pending_monitor_downs.push_back(PortMonitorDown {
                owner_exit_receipt: None,
                observer: m.observer,
                mref: m.mref,
                object,
                reason: reason.clone(),
            });
        }
        observer
    }

    /// Reserve exact selected pending-DOWN storage before port mutation.
    fn reserve_selected_monitor_downs(
        &mut self,
        additional: usize,
    ) -> Result<(), PortIdentityError> {
        #[cfg(any(test, feature = "fault-inject"))]
        if std::mem::take(&mut self.fail_next_monitor_down_reservation) {
            return Err(PortIdentityError::Storage);
        }
        let admitted = self
            .pending_monitor_down_credits
            .load(Ordering::Acquire)
            .checked_add(additional)
            .ok_or(PortIdentityError::Storage)?;
        self.pending_monitor_downs
            .try_reserve(admitted)
            .map_err(|_| PortIdentityError::Storage)
    }

    /// Reserve retained storage for the original close's exact monitor cohort.
    /// No table, monitor or notification mutation occurs on refusal.
    ///
    /// # Errors
    /// Returns the original identity or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_trace_monitor_down_retention(
        &self,
        port: &DreamPort,
    ) -> Result<PreparedPortTraceMonitorDownRetention, PortIdentityError> {
        let key = self.require_local_port(port)?;
        let count = self.monitored_by.get(&key).map_or(0, Vec::len);
        self.pending_monitor_down_credits
            .load(Ordering::Acquire)
            .checked_add(count)
            .ok_or(PortIdentityError::Storage)?;
        let mut downs = Vec::new();
        downs
            .try_reserve_exact(count)
            .map_err(|_| PortIdentityError::Storage)?;
        Ok(PreparedPortTraceMonitorDownRetention {
            credits: Arc::clone(&self.pending_monitor_down_credits),
            prepared_count: count,
            reserved_count: 0,
            downs,
        })
    }

    /// Move only the same synchronous close's pending-DOWN suffix.
    /// Each withdrawn slot remains reserved in the same original queue.
    ///
    /// # Panics
    /// Panics if the original suffix, queue or preadmitted capacity was lost.
    #[doc(hidden)]
    pub fn withdraw_trace_monitor_down_suffix(
        &mut self,
        checkpoint: usize,
        retained: &mut PreparedPortTraceMonitorDownRetention,
    ) {
        assert!(Arc::ptr_eq(
            &retained.credits,
            &self.pending_monitor_down_credits
        ));
        assert!(retained.downs.is_empty() && retained.reserved_count == 0);
        assert!(checkpoint <= self.pending_monitor_downs.len());
        assert_eq!(
            self.pending_monitor_downs.len() - checkpoint,
            retained.prepared_count
        );
        assert!(retained.prepared_count <= retained.downs.capacity());
        let previous = retained
            .credits
            .fetch_add(retained.prepared_count, Ordering::AcqRel);
        assert!(
            previous.checked_add(retained.prepared_count).is_some(),
            "close queue credit was preadmitted"
        );
        retained.reserved_count = retained.prepared_count;
        while self.pending_monitor_downs.len() > checkpoint {
            retained.downs.push(
                self.pending_monitor_downs
                    .pop_back()
                    .expect("same close suffix"),
            );
        }
        retained.downs.reverse();
    }

    /// Restore the original close's DOWNs using their original queue credit.
    /// Every other producer reserves around these outstanding physical seats.
    ///
    /// # Panics
    /// Panics if the original queue, suffix or admitted capacity was lost.
    #[doc(hidden)]
    pub fn restore_trace_monitor_down_suffix(
        &mut self,
        retained: &mut PreparedPortTraceMonitorDownRetention,
    ) {
        assert!(Arc::ptr_eq(
            &retained.credits,
            &self.pending_monitor_down_credits
        ));
        assert_eq!(retained.reserved_count, retained.downs.len());
        assert!(
            self.pending_monitor_downs.capacity() - self.pending_monitor_downs.len()
                >= retained.downs.len()
        );
        retained.release_credit();
        self.pending_monitor_downs.extend(retained.downs.drain(..));
    }

    /// Capture the original pending-DOWN suffix boundary before owner close.
    #[doc(hidden)]
    #[must_use]
    pub fn monitor_down_checkpoint(&self) -> usize {
        self.pending_monitor_downs.len()
    }

    /// Fence only DOWNs appended by the same synchronous close callback.
    ///
    /// # Panics
    /// Panics if the original FIFO checkpoint has been withdrawn concurrently.
    #[doc(hidden)]
    pub fn fence_owner_exit_downs(&mut self, checkpoint: usize, receipt: &PortOwnerExitReceipt) {
        assert!(checkpoint <= self.pending_monitor_downs.len());
        for down in self.pending_monitor_downs.iter_mut().skip(checkpoint) {
            down.owner_exit_receipt = Some(receipt.clone());
        }
    }

    /// Borrow the selected pending-DOWN FIFO without withdrawing a source.
    ///
    /// The consumer may inspect and prepare the front, then commit that exact
    /// source allocation-free. Dropping this guard leaves every uncommitted
    /// source in original order.
    #[doc(hidden)]
    pub fn guard_monitor_downs(&mut self) -> GuardedPortMonitorDowns<'_> {
        GuardedPortMonitorDowns {
            pending: &mut self.pending_monitor_downs,
        }
    }

    fn retain_first_incident(
        first: &mut Option<Box<dyn std::any::Any + Send>>,
        result: std::thread::Result<()>,
    ) {
        if let Err(incident) = result {
            if first.is_none() {
                *first = Some(incident);
            } else if let Err(secondary) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(secondary);
            }
        }
    }

    /// Retire every queued monitor DOWN during committed whole-VM shutdown.
    ///
    /// Global halt suppresses process notification, but the immutable reason
    /// owners already queued by earlier port deaths must still be destroyed
    /// under containment before the port table itself is released.
    #[doc(hidden)]
    pub fn shutdown_retire_monitor_downs(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        let mut incident = None;
        while let Some(down) = self.pending_monitor_downs.pop_front() {
            Self::retain_first_incident(&mut incident, down.retire());
        }
        incident
    }

    /// Drop a queued-but-undelivered DOWN for `mref` (`demonitor(Ref, [flush])`).
    ///
    /// Returns `true` if an entry was removed. A monitored port that dies moves
    /// its DOWN out of the port's observer set and into the pending-delivery
    /// queue in one step, so between the death and the scheduler's delivery the
    /// DOWN is in neither the observer set ([`Self::remove_port_monitor`]) nor
    /// the observer's mailbox. `[flush]` sweeps all three places, so it discards
    /// the DOWN whichever window it lands in.
    ///
    /// # Errors
    ///
    /// Returns `PortIdentityError::NonLocalRef` if `mref` is not local to this
    /// table's identity domain.
    pub fn discard_pending_monitor_down(
        &mut self,
        mref: &DreamRef,
    ) -> Result<bool, PortIdentityError> {
        {
            let Some(down) = self.take_pending_monitor_down(mref)? else {
                return Ok(false);
            };
            down.retire()
                .map(|()| true)
                .map_err(|_| PortIdentityError::Storage)
        }
    }

    /// Withdraw one selected queued DOWN for a demonitor flush.
    ///
    /// Unlike the default discard-only boundary, this selected method returns
    /// the exact source so its retained reason can be retired outside
    /// port-table authority and under the caller's containment discipline.
    /// Removal is allocation-free and preserves the order of every other
    /// pending notification.
    #[doc(hidden)]
    pub fn take_pending_monitor_down(
        &mut self,
        mref: &DreamRef,
    ) -> Result<Option<PortMonitorDown>, PortIdentityError> {
        self.require_local_ref(mref)?;
        let Some(position) = self
            .pending_monitor_downs
            .iter()
            .position(|down| &down.mref == mref)
        else {
            return Ok(None);
        };
        Ok(self.pending_monitor_downs.remove(position))
    }

    /// Install one selected immutable opaque data owner on a live port.
    ///
    /// The source is conserved on a missing port. A successful replacement
    /// returns the displaced owner so its destructor can run under scheduler
    /// containment after the table borrow has ended.
    ///
    /// # Errors
    ///
    /// Returns the foreign identity rejection together with the exact input
    /// owner, without mutating this table.
    #[doc(hidden)]
    pub fn set_port_data_owned(
        &mut self,
        port: &DreamPort,
        data: OwnedTerm,
    ) -> Result<SelectedPortDataSet, (PortIdentityError, OwnedTerm)> {
        let port_id = match self.require_local_port(port) {
            Ok(port_id) => port_id,
            Err(error) => return Err((error, data)),
        };
        if !self.port_exists(port_id) {
            return Ok(SelectedPortDataSet::Missing(data));
        }
        if !self.port_data.contains_key(&port_id) {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_port_data_reservation) {
                return Err((PortIdentityError::Storage, data));
            }
            if self.port_data.try_reserve(1).is_err() {
                return Err((PortIdentityError::Storage, data));
            }
        }
        let previous = self.port_data.insert(port_id, data);
        Ok(SelectedPortDataSet::Stored(SelectedPortDataUpdate {
            previous,
        }))
    }

    /// Reserve one selected opaque-data replacement while the exact source
    /// remains owned by a borrowing commit guard.
    ///
    /// Every map growth point completes before the caller publishes its BEAM
    /// terminal. The returned guard then commits without allocation.
    #[doc(hidden)]
    pub fn prepare_port_data_owned(
        &mut self,
        port: &DreamPort,
        source: OwnedTerm,
    ) -> Result<SelectedPortDataPreparation<'_>, (PortIdentityError, OwnedTerm)> {
        let port_id = match self.require_local_port(port) {
            Ok(port_id) => port_id,
            Err(error) => return Err((error, source)),
        };
        if !self.port_exists(port_id) {
            return Ok(SelectedPortDataPreparation::Missing(source));
        }
        if !self.port_data.contains_key(&port_id) {
            #[cfg(test)]
            if std::mem::take(&mut self.fail_next_port_data_reservation) {
                return Err((PortIdentityError::Storage, source));
            }
            if self.port_data.try_reserve(1).is_err() {
                return Err((PortIdentityError::Storage, source));
            }
        }
        Ok(SelectedPortDataPreparation::Prepared(PreparedPortDataSet {
            table: self,
            port_id,
            source,
        }))
    }

    /// Snapshot one live selected port's immutable opaque data owner.
    ///
    /// The outer `Option` distinguishes a missing port from its initial
    /// `undefined` slot. A stored value is cloned while the table remains
    /// borrowed and survives independently through destination construction.
    ///
    /// # Errors
    ///
    /// Returns [`PortIdentityError::NonLocalPort`] for an identity outside
    /// this table's VM domain.
    #[doc(hidden)]
    pub fn get_port_data_owned(
        &self,
        port: &DreamPort,
    ) -> Result<Option<SelectedPortDataSnapshot>, PortIdentityError> {
        let port_id = self.require_local_port(port)?;
        if !self.port_exists(port_id) {
            return Ok(None);
        }
        Ok(Some(match self.port_data.get(&port_id) {
            Some(data) => SelectedPortDataSnapshot::Value(data.clone()),
            None => SelectedPortDataSnapshot::Undefined,
        }))
    }

    /// Iterate over the VM-owned identifiers of all open ports.
    ///
    /// Returns one [`DreamPort`] per open port, in unspecified order (matching
    /// OTP's `erlang:ports/0` which makes no ordering guarantee).
    ///
    /// Used by `erlang:ports/0` in `dreamvm-interp` to build the port-term list.
    ///
    /// OTP source: `ports_0` / `erts_ptab_list`.
    pub fn port_ids(&self) -> impl Iterator<Item = DreamPort> + '_ {
        self.ports
            .values()
            .map(|p| p.id.clone())
            .chain(self.ram_files.values().map(|(_, id, _)| id.clone()))
            .chain(self.inet_port_ids())
            .chain(self.classic_ports.values().filter_map(|seat| match seat {
                ClassicPortSeat::Live { port, .. } => Some(port.clone()),
                ClassicPortSeat::Pending { .. } => None,
            }))
            .chain(self.ip_tracers.values().map(|(_, id, _, _)| id.clone()))
    }

    fn inet_port_ids(&self) -> impl Iterator<Item = DreamPort> + '_ {
        self.inet_drivers.values().map(|(_, id, ..)| id.clone())
    }

    /// Number of committed ports across the VM's sibling tables.
    #[must_use]
    pub fn vm_port_count(&self) -> usize {
        self.id_gen.selected_port_count()
    }

    /// Number of currently open ports of every supported kind.
    pub fn len(&self) -> usize {
        self.occupied_slots()
    }

    /// Returns `true` if no ports are open.
    pub fn is_empty(&self) -> bool {
        self.occupied_slots() == 0
    }

    /// Whether any port message is queued for owner delivery.
    #[inline]
    pub fn has_pending_messages(&self) -> bool {
        self.pending_messages.load(Ordering::Relaxed) != 0
            || !self.pending_port_deliveries.is_empty()
            || (self.installed_classic_io != 0
                && self.inet_drivers.values().any(|(_, _, _, io)| {
                    io.as_ref().is_some_and(PendingClassicAsyncIo::is_nominated)
                }))
            || ((self.installed_classic_io != 0 || self.installed_classic_accepts != 0)
                && self.classic_ports.values().any(|seat| match seat {
                    ClassicPortSeat::Pending { .. } => false,
                    ClassicPortSeat::Live { accepts, .. } => {
                        accepts
                            .io
                            .first()
                            .is_some_and(PendingClassicAsyncIo::is_nominated)
                            || accepts.operations.iter().any(|operation| {
                                operation.is_nominated() || !operation.caller_is_live()
                            })
                    }
                }))
    }
}

fn normal_owned_down_reason() -> OwnedTerm {
    OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"))
}

fn subtract_pending_messages(pending_messages: &AtomicUsize, count: usize) {
    if count == 0 {
        return;
    }
    let _ = pending_messages.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_sub(count))
    });
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selected_trace_batch_rejects_another_vm_command_authority() {
        let mut first = PortTable::new(VmIdentityDomain::new());
        let mut second = PortTable::new(VmIdentityDomain::new());
        first.io_accounting = Arc::new(IoAccounting::new());
        second.io_accounting = Arc::new(IoAccounting::new());
        let first_owner = make_pid(&first, 1);
        let second_owner = make_pid(&second, 1);
        let first_port = first.register_ram_file(true, first_owner).unwrap();
        let second_port = second.register_ram_file(true, second_owner).unwrap();
        assert_eq!(
            first.require_local_port(&first_port).unwrap(),
            second.require_local_port(&second_port).unwrap()
        );
        let mut batch = first
            .prepare_selected_trace_port_batch(vec![(first_port, vec![131, 97, 1])])
            .unwrap();
        let first_io = Arc::clone(&first.io_accounting);
        let second_io = Arc::clone(&second.io_accounting);
        let command = [1, 0, 0, 0, 3];
        let mut prepared = second
            .prepare_ram_file_command(&second_port, &command)
            .unwrap()
            .unwrap();
        assert_eq!(
            batch.commit_next_in(&mut prepared.trace_commit_authority()),
            Some(false)
        );
        assert_eq!(first_io.totals(), (0, 0));
        assert_eq!(second_io.totals(), (0, 0));
        let (_, sources) = prepared.commit();
        sources
            .retire()
            .expect("original callback sources retire after the table loan");
        assert_eq!(first_io.totals(), (0, 0));
        assert_eq!(second_io.totals(), (0, command.len() as u64));
        assert_eq!(second.pending_messages.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn selected_ram_trace_precedes_prepared_command_without_publishing_it() {
        for commit_command in [false, true] {
            let mut table = PortTable::new(VmIdentityDomain::new());
            let owner = make_pid(&table, 1);
            let port = table.register_ram_file(true, owner).expect("RAM port");
            let accounting = Arc::clone(&table.io_accounting);
            let baseline = accounting.totals().1;
            let mut traces = table
                .prepare_selected_trace_port_batch(vec![(port.clone(), vec![131, 97, 1])])
                .expect("admit same-driver trace");
            let command = [1, 0, 0, 0, 3];
            let mut prepared = table
                .prepare_ram_file_command(&port, &command)
                .expect("prepare open")
                .expect("RAM driver");
            assert_eq!(accounting.totals().1, baseline);
            assert_eq!(
                traces.commit_next_in(&mut prepared.trace_commit_authority()),
                Some(true)
            );
            assert_eq!(accounting.totals().1, baseline + 3);
            assert_eq!(prepared.table.pending_messages.load(Ordering::Relaxed), 0);
            assert_eq!(
                prepared.table.ram_files[&prepared.port_id].0.pending_len(),
                0
            );
            if commit_command {
                let (_, sources) = prepared.commit();
                sources
                    .retire()
                    .expect("original callback sources retire after the table loan");
                assert_eq!(accounting.totals().1, baseline + 3 + command.len() as u64);
                assert_eq!(table.pending_messages.load(Ordering::Relaxed), 1);
                assert_eq!(table.ram_files.values().next().unwrap().0.pending_len(), 1);
            } else {
                drop(prepared);
                assert_eq!(accounting.totals().1, baseline + 3);
                assert_eq!(table.pending_messages.load(Ordering::Relaxed), 0);
                assert_eq!(table.ram_files.values().next().unwrap().0.pending_len(), 0);
            }
        }
    }

    #[test]
    fn selected_ram_command_profiles_only_committed_callback() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let journal = Arc::clone(&table.profile_activity);
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner)
            .expect("local RAM port");
        let command = [1, 0, 0, 0, 3];
        let abandoned = table
            .prepare_ram_file_command(&port, &command)
            .expect("prepare open command")
            .expect("RAM driver");
        assert!(journal.front().is_none());
        drop(abandoned);
        assert!(table.selected_port_profile_front().is_none());

        let prepared = table
            .prepare_ram_file_command(&port, &command)
            .expect("prepare command again")
            .expect("RAM driver");
        let (captured, sources) = prepared.commit();
        assert!(captured);
        sources
            .retire()
            .expect("callback sources retire after the table loan");
        let active = table.selected_port_profile_front().expect("active edge");
        assert_eq!(active.port, port);
        assert!(active.active);
        table.selected_port_profile_pop();
        let inactive = table.selected_port_profile_front().expect("inactive edge");
        assert_eq!(inactive.port, port);
        assert!(!inactive.active);
        assert!(active.sequence < inactive.sequence);
        table.selected_port_profile_pop();
        assert!(table.selected_port_profile_front().is_none());
    }

    fn local_handle() -> tokio::runtime::Handle {
        use std::sync::OnceLock;
        static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
        let rt = RT.get_or_init(|| tokio::runtime::Runtime::new().expect("test tokio runtime"));
        rt.handle().clone()
    }

    fn make_pid(table: &PortTable, n: u32) -> DreamPid {
        table
            .identity_domain()
            .mint_pid(n, 0)
            .expect("valid test pid")
    }

    #[test]
    fn classic_pending_rollback_retains_original_authority_after_vm_sealing() {
        let domain = VmIdentityDomain::new();
        let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(domain.clone());
        let mut table = PortTable::new(domain.clone());
        let monitors = Arc::new(dreamvm_bif_inet::InetMonitorRegistry::new_in_domain(
            domain.clone(),
        ));
        let deliveries = Arc::new(
            dreamvm_resources::socket_delivery::SocketDeliveryRegistry::new(domain.clone()),
        );
        table.fail_next_port_data_reservation = true;
        assert!(matches!(
            table.prepare_classic_port_admission(
                make_pid(&table, 1),
                Arc::clone(&monitors),
                Arc::clone(&deliveries)
            ),
            Err(crate::ResidentPortOpenError::SystemLimit)
        ));
        assert!(table.classic_ports.is_empty());
        assert!(table.port_data.is_empty());
        let mut overlapping = table
            .prepare_classic_port_admission(
                make_pid(&table, 2),
                Arc::clone(&monitors),
                Arc::clone(&deliveries),
            )
            .expect("overlapping pending data seat");
        let mut admission = table
            .prepare_classic_port_admission(make_pid(&table, 1), monitors, deliveries)
            .expect("original pending seat");
        assert_eq!(table.classic_ports.len(), 2);
        assert!(
            table
                .classic_port_locator(admission.port())
                .unwrap()
                .is_none()
        );
        assert_eq!(table.port_data.len(), 2);
        assert!(
            table
                .selected_port_data_plan(admission.port())
                .unwrap()
                .is_none()
        );
        assert!(!table.remove_port(admission.port()).unwrap().removed);
        assert_eq!(table.port_data.len(), 2);
        drop(runtime);
        assert!(table.classic_admission_key(&admission).is_err());
        let mut foreign = PortTable::new(domain);
        assert!(
            foreign
                .rollback_classic_port_admission(&mut admission)
                .is_err()
        );
        assert_eq!(table.classic_ports.len(), 2);
        table
            .rollback_classic_port_admission(&mut admission)
            .unwrap();
        assert_eq!(table.classic_ports.len(), 1);
        assert_eq!(table.port_data.len(), 1);
        assert!(admission.retired_backend_data.is_some());
        table
            .rollback_classic_port_admission(&mut overlapping)
            .unwrap();
        assert!(table.classic_ports.is_empty());
        assert!(table.port_data.is_empty());
        overlapping.retire().unwrap();
        assert!(admission.live_reservation.is_none());
        assert!(
            table
                .rollback_classic_port_admission(&mut admission)
                .is_err()
        );
        admission.retire().unwrap();
    }

    fn echo_config() -> PortConfig {
        PortConfig {
            program: "/bin/echo".to_string(),
            args: vec!["hello".to_string()],
            binary_mode: true,
            ..Default::default()
        }
    }

    fn cat_config() -> PortConfig {
        PortConfig {
            program: "/bin/cat".to_string(),
            binary_mode: true,
            ..Default::default()
        }
    }

    fn make_ref(table: &PortTable, n: u32) -> DreamRef {
        table
            .identity_domain()
            .mint_ref([n, 0, 0])
            .expect("valid test ref")
    }

    fn take_test_monitor_downs(table: &mut PortTable) -> Vec<PortMonitorDown> {
        {
            let mut guard = table.guard_monitor_downs();
            let mut downs = Vec::new();
            while let Some(down) = guard.commit_front() {
                downs.push(down);
            }
            downs
        }
    }

    fn take_test_port_messages(table: &mut PortTable) -> Vec<(DreamPort, DreamPid, PortMessage)> {
        table
            .stage_selected_port_deliveries()
            .expect("test port-delivery staging");
        let mut messages = Vec::new();
        loop {
            let Some(mut delivery) = table.take_selected_port_delivery_front() else {
                break;
            };
            if delivery.is_read_episode() {
                loop {
                    let live = table
                        .prepare_selected_read_episode(&mut delivery)
                        .expect("prepare original test read");
                    if !live {
                        delivery
                            .retire()
                            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
                        break;
                    }
                    let (port, owner, _, _, message) = delivery.parts();
                    if !matches!(message, PortMessage::ReadProgress) {
                        messages.push((
                            port.clone(),
                            owner.clone(),
                            message.clone_delivery().expect("actual prepared output"),
                        ));
                    }
                    if !delivery.advance_read_episode() {
                        delivery
                            .retire_completed()
                            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
                        break;
                    }
                }
            } else {
                let (port, owner, _, _, message) = delivery.into_parts();
                messages.push((port, owner, message));
            }
        }
        messages
    }

    fn take_test_busy_suspends(table: &mut PortTable) -> Vec<(DreamPid, DreamPort)> {
        {
            let mut guard = table.guard_busy_suspends();
            let mut events = Vec::new();
            while guard.front().is_some() {
                if !guard.front_recipients_frozen() {
                    guard.freeze_front_recipients(Vec::new());
                }
                while guard.next_front_recipient().is_some() {
                    guard.mark_front_recipient_delivered();
                }
                let event = guard
                    .commit_front()
                    .expect("an empty frozen recipient set is complete");
                events.push(event);
            }
            events
        }
    }

    fn close_owned_fixture_ports(
        table: &mut PortTable,
        owner: &DreamPid,
    ) -> Result<Vec<(DreamPort, DreamPid)>, PortIdentityError> {
        let mut closed = Vec::new();
        while let Some(port) = table.shutdown_next_port(Some(owner))? {
            let prepared = table
                .prepare_port_close(&port)?
                .expect("original fixture Port");
            let (source, _) = prepared.commit(&normal_owned_down_reason());
            let (port, owner, data) = source.into_parts();
            data.retire().expect("original fixture data retires");
            closed.push((port, owner));
        }
        Ok(closed)
    }

    /// `add_port_monitor` records observers a live port; `port_monitored_by`
    /// lists them in insertion order; `remove_port_monitor` drops one.
    #[test]
    fn port_monitor_add_readback_remove() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open_port");
        let (a, b) = (make_pid(&table, 2), make_pid(&table, 3));
        assert!(
            table
                .add_port_monitor(
                    &port_id,
                    PortMonitor {
                        mref: make_ref(&table, 1),
                        observer: a.clone(),
                        name: None
                    }
                )
                .expect("local monitor")
        );
        assert!(
            table
                .add_port_monitor(
                    &port_id,
                    PortMonitor {
                        mref: make_ref(&table, 2),
                        observer: b.clone(),
                        name: None
                    }
                )
                .expect("local monitor")
        );
        assert_eq!(
            table.port_monitored_by(&port_id).expect("local port"),
            vec![a.clone(), b.clone()]
        );

        assert!(
            table
                .remove_port_monitor(&port_id, &make_ref(&table, 1))
                .expect("local identities")
                .is_some()
        );
        assert_eq!(
            table.port_monitored_by(&port_id).expect("local port"),
            vec![b]
        );
        // Removing an unknown ref is a no-op.
        assert!(
            table
                .remove_port_monitor(&port_id, &make_ref(&table, 999))
                .expect("local identities")
                .is_none()
        );

        // Monitoring a dead port id is refused (caller then delivers noproc).
        let dead = table
            .identity_domain()
            .mint_port(9_999)
            .expect("valid test port");
        assert!(
            !table
                .add_port_monitor(
                    &dead,
                    PortMonitor {
                        mref: make_ref(&table, 5),
                        observer: a,
                        name: None
                    }
                )
                .expect("local identities")
        );
        let _ = table.close_port(&port_id);
    }

    #[test]
    fn selected_close_retains_one_reason_for_fifo_monitor_downs() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open selected port");
        for ordinal in [7, 8] {
            table
                .add_port_monitor(
                    &port,
                    PortMonitor {
                        mref: make_ref(&table, ordinal),
                        observer: observer.clone(),
                        name: None,
                    },
                )
                .expect("local monitor identities");
        }
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));

        let prepared = table
            .prepare_port_close(&port)
            .expect("local Port")
            .expect("live original Port");
        let (closed, _) = prepared.commit(&reason);
        closed
            .retire_port_data()
            .expect("original close sources retire");
        drop(reason);
        let downs = take_test_monitor_downs(&mut table);
        assert_eq!(downs.len(), 2);
        assert_eq!(downs[0].mref, make_ref(&table, 7));
        assert_eq!(downs[1].mref, make_ref(&table, 8));
        for down in downs {
            assert_eq!(
                down.reason
                    .as_portable_atom()
                    .map(erly_symbols::Atom::as_str),
                Some("boom")
            );
        }
    }

    #[test]
    fn selected_monitor_down_guard_restores_uncommitted_front() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        let mref = make_ref(&table, 17);
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: mref.clone(),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("local monitor identities");
        let receipt = PortOwnerExitReceipt::new(Arc::clone(table.data_notify()));
        receipt.bind_target(table.data_notify());
        let mut retained = table
            .prepare_trace_monitor_down_retention(&port)
            .expect("original close suffix storage");
        let checkpoint = table.monitor_down_checkpoint();
        table.close_port(&port).expect("local port");
        table.withdraw_trace_monitor_down_suffix(checkpoint, &mut retained);
        retained.fence_owner_exit(&receipt);
        assert_eq!(
            table.pending_monitor_down_credits.load(Ordering::Acquire),
            1
        );
        let original_capacity = table.pending_monitor_downs.capacity();
        let mut later_refs = Vec::new();
        // Consume all physically free seats and admit one further immediate
        // DOWN while the original close suffix still owns its queue credit.
        for index in 0..original_capacity {
            let later = make_ref(
                &table,
                100 + u32::try_from(index).expect("fixture queue coordinate"),
            );
            table
                .prepare_port_monitor_noproc(
                    observer.clone(),
                    later.clone(),
                    PortDownObject::Handle(port.clone()),
                )
                .expect("later immediate DOWN admission")
                .commit();
            later_refs.push(later);
        }
        assert!(table.pending_monitor_downs.capacity() - table.pending_monitor_downs.len() >= 1);
        let capacity = table.pending_monitor_downs.capacity();
        table.restore_trace_monitor_down_suffix(&mut retained);
        assert_eq!(
            table.pending_monitor_downs.capacity(),
            capacity,
            "restoration never allocates"
        );
        assert_eq!(
            table.pending_monitor_down_credits.load(Ordering::Acquire),
            0
        );
        retained
            .retire()
            .expect("empty original suffix source retirement");
        // The immediate notifications retain their own refs and order; the
        // original close DOWN still retains its original owner-exit fence.
        for expected in later_refs {
            let down = table
                .guard_monitor_downs()
                .commit_front()
                .expect("later immediate DOWN");
            assert_eq!(down.mref, expected);
            down.retire().expect("immediate DOWN retirement");
        }
        receipt.settle();
        assert!(receipt.is_settled());
        assert_eq!(table.is_port_open(&port), Ok(false));

        {
            let guard = table.guard_monitor_downs();
            assert_eq!(guard.front().expect("queued DOWN").mref, mref);
            assert!(
                guard.publishable_front().is_none(),
                "target close acknowledgement cannot publish Port DOWN before process DOWN"
            );
        }
        assert!(
            table.guard_monitor_downs().publishable_front().is_none(),
            "dropping the borrowing guard preserves the same publication gate"
        );
        receipt.release_downs();
        let mut guard = table.guard_monitor_downs();
        assert_eq!(
            guard
                .publishable_front()
                .expect("released original DOWN")
                .mref,
            mref
        );
        assert_eq!(guard.commit_front().expect("commit exact front").mref, mref);
        assert!(guard.is_empty());
    }

    #[test]
    fn selected_delivery_guard_reserves_before_withdrawal_and_keeps_fifo() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("local owner");
        table.write(&port, &[2]).expect("queue ram-file reply");
        assert!(table.has_pending_messages());

        table.fail_next_port_delivery_reservation = true;
        assert!(matches!(
            table.guard_port_deliveries(),
            Err(PortIdentityError::Storage)
        ));
        assert!(
            table.has_pending_messages(),
            "reserve rejection must leave the ram-file reply installed"
        );

        {
            let guard = table.guard_port_deliveries().expect("stage exact reply");
            let (front_port, front_owner, _binary_mode, _owner_linked, message) =
                guard.front().expect("one guarded delivery").parts();
            assert_eq!(front_port, &port);
            assert_eq!(front_owner, &owner);
            assert!(matches!(message, PortMessage::RamReply(_)));
        }
        let delivery = {
            let mut guard = table
                .guard_port_deliveries()
                .expect("uncommitted front remains staged");
            let delivery = guard.commit_front().expect("commit exact front");
            assert_eq!(delivery.parts().0, &port);
            assert!(guard.is_empty());
            delivery
        };
        drop(delivery);
        assert!(!table.has_pending_messages());

        let next_owner = make_pid(&table, 2);
        let prepared = table
            .prepare_port_bang_connect(&port, &owner, next_owner)
            .expect("local original identities")
            .expect("live original owner");
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            1
        );
        let replies = table.pending_port_deliveries.capacity();
        for _ in 0..replies {
            table.write(&port, &[2]).expect("actual RAM callback reply");
        }
        {
            let _guard = table
                .guard_port_deliveries()
                .expect("admit replies without spending Connected capacity");
        }
        assert!(table.pending_port_deliveries.capacity() > table.pending_port_deliveries.len());
        let admitted_capacity = table.pending_port_deliveries.capacity();
        let _ = prepared
            .commit(&mut table)
            .unwrap_or_else(|_| panic!("live original owner"));
        assert_eq!(
            table.pending_port_deliveries.capacity(),
            admitted_capacity,
            "accepted Connected appends without growth"
        );
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            0
        );
        let mut retired = Vec::new();
        {
            let mut guard = table
                .guard_port_deliveries()
                .expect("same original delivery queue");
            for _ in 0..replies {
                let reply = guard.commit_front().expect("actual earlier RAM reply");
                assert!(matches!(reply.message, PortMessage::RamReply(_)));
                retired.push(reply);
            }
            let connected = guard
                .commit_front()
                .expect("accepted Connected follows staged replies");
            assert!(matches!(connected.message, PortMessage::Connected));
            retired.push(connected);
            assert!(guard.is_empty());
        }
        drop(retired);
        let current_owner = table.owner_snapshot(&port).unwrap().unwrap();
        let canceled = table
            .prepare_port_bang_connect(&port, &current_owner, owner.clone())
            .expect("local original identities")
            .expect("live current owner");
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            1
        );
        drop(canceled);
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            0
        );
        assert!(table.pending_port_deliveries.is_empty());

        let closed = table
            .close_port(&port)
            .expect("local port")
            .expect("ram-file port remains live");
        drop(closed);
    }

    #[test]
    fn selected_close_reservation_failure_preserves_each_live_source() {
        enum CloseKind {
            Explicit,
            Natural,
        }

        let handle = local_handle();
        for kind in [CloseKind::Explicit, CloseKind::Natural] {
            let mut table = PortTable::new(VmIdentityDomain::new());
            let owner = make_pid(&table, 1);
            let observer = make_pid(&table, 2);
            let port = table
                .open_port(&cat_config(), owner.clone(), &handle)
                .expect("open selected port");
            let mref = make_ref(&table, 19);
            table
                .add_port_monitor(
                    &port,
                    PortMonitor {
                        mref: mref.clone(),
                        observer,
                        name: None,
                    },
                )
                .expect("local monitor identities");
            table.fail_next_monitor_down_reservation = true;

            let error = match kind {
                CloseKind::Explicit => match table.close_port(&port) {
                    Err(error) => error,
                    Ok(_) => panic!("explicit close mutated despite reserve failure"),
                },
                CloseKind::Natural => match table.remove_port(&port) {
                    Err(error) => error,
                    Ok(_) => panic!("natural close mutated despite reserve failure"),
                },
            };
            assert_eq!(error, PortIdentityError::Storage);
            assert_eq!(table.is_port_open(&port), Ok(true));
            assert!(table.owner_linked(&port).expect("local live port"));
            assert_eq!(
                table.port_monitored_by(&port).expect("live monitor set"),
                vec![make_pid(&table, 2)]
            );
            assert!(table.guard_monitor_downs().is_empty());
        }
    }

    #[test]
    fn selected_halt_retires_preexisting_and_new_close_downs() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("open selected RAM-file port");
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: make_ref(&table, 61),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("install live selected port monitor");
        table.pending_monitor_downs.push_back(PortMonitorDown {
            owner_exit_receipt: None,
            observer,
            mref: make_ref(&table, 60),
            object: PortDownObject::Name(AtomIndex::pack(
                erly_symbols::Atom::known("old_port"),
                0,
                0,
            )),
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("old_reason")),
        });

        let (closed, _) = table
            .prepare_port_close(&port)
            .expect("local Port")
            .expect("live fixture Port")
            .commit(&normal_owned_down_reason());
        closed
            .retire_port_data()
            .expect("original close sources retire");
        assert_eq!(table.pending_monitor_downs.len(), 2);

        assert!(table.shutdown_retire_monitor_downs().is_none());
        assert!(table.guard_monitor_downs().is_empty());
    }

    #[test]
    fn selected_shutdown_owner_close_bypasses_refusal_and_retires_indexes() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let marker = std::env::temp_dir().join(format!(
            "dreamvm-owner-close-no-entered-runtime-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&marker);
        let os_config = PortConfig {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                "read _ || :; printf closed > \"$DREAM_PORT_CLOSE_MARKER\"".to_string(),
            ],
            env: vec![(
                "DREAM_PORT_CLOSE_MARKER".to_string(),
                Some(marker.to_string_lossy().into_owned()),
            )],
            binary_mode: true,
            ..PortConfig::default()
        };
        let os_port = table
            .open_port(&os_config, owner.clone(), &handle)
            .expect("open selected shutdown OS port");
        let ram_port = table
            .register_ram_file(true, owner.clone())
            .expect("open selected shutdown RAM-file port");
        for (ordinal, port) in [(51, &os_port), (52, &ram_port)] {
            table
                .add_port_monitor(
                    port,
                    PortMonitor {
                        mref: make_ref(&table, ordinal),
                        observer: observer.clone(),
                        name: None,
                    },
                )
                .expect("monitor selected shutdown port");
            let data = OwnedTerm::portable_atom(erly_symbols::Atom::known("shutdown_port_data"));
            match table
                .set_port_data_owned(port, data)
                .expect("install selected shutdown port data")
            {
                SelectedPortDataSet::Stored(update) => {
                    update.retire().expect("empty displaced data retires")
                }
                SelectedPortDataSet::Missing(_) => {
                    panic!("selected shutdown port remains live")
                }
            }
            table
                .drop_owner_link(port)
                .expect("selected shutdown owner link");
        }
        table.fail_next_monitor_down_reservation_for_test();
        assert!(
            tokio::runtime::Handle::try_current().is_err(),
            "the shutdown proof must run without an entered Tokio runtime"
        );

        let mut retired = 0_usize;
        let incident = table
            .shutdown_close_ports_for_owner(&owner, |closed| {
                retired += 1;
                assert!(closed.has_port_data());
                closed.finish().expect("original shutdown sources retire");
            })
            .expect("shutdown closes one exact local owner without reserving");

        assert!(incident.is_none());
        assert_eq!(retired, 2);
        for port in [&os_port, &ram_port] {
            assert_eq!(table.is_port_open(port), Ok(false));
            let key = port
                .local_parts(table.identity_domain())
                .expect("selected test port is local");
            assert!(!table.port_data.contains_key(&key));
            assert!(table.id_gen.selected_port_links(key).unwrap().is_empty());
            assert!(!table.monitored_by.contains_key(&key));
        }
        assert!(table.guard_monitor_downs().is_empty());
        assert!(
            table.fail_next_monitor_down_reservation,
            "shutdown must not spend ordinary DOWN reservation"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !marker.is_file() {
            assert!(
                std::time::Instant::now() < deadline,
                "admitting-runtime close left the OS child waiting for command EOF"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            std::fs::read_to_string(&marker).expect("read selected close marker"),
            "closed"
        );
        let _ = std::fs::remove_file(marker);
    }

    #[test]
    fn selected_shutdown_finishes_later_ports_after_close_panic() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let first = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open first selected OS port");
        let second = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open second selected OS port");
        let ram = table
            .register_ram_file(true, owner.clone())
            .expect("open selected RAM-file port");
        for (ordinal, port) in [(61, &first), (62, &second), (63, &ram)] {
            table
                .add_port_monitor(
                    port,
                    PortMonitor {
                        mref: make_ref(&table, ordinal),
                        observer: observer.clone(),
                        name: None,
                    },
                )
                .expect("monitor selected panic-completion port");
        }
        table.fail_next_shutdown_port_close_for_test();

        let mut retired = 0;
        let incident = table
            .shutdown_close_ports_for_owner(&owner, |closed| {
                closed.finish().expect("original shutdown sources retire");
                retired += 1;
            })
            .expect("exact local owner");
        assert!(incident.is_some());
        assert_eq!(retired, 3);
        for port in [&first, &second, &ram] {
            assert_eq!(table.is_port_open(port), Ok(false));
        }
        assert!(table.guard_monitor_downs().is_empty());
    }

    #[test]
    fn selected_bang_close_preserves_then_retires_exact_terminal_sources() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("register selected port");
        let monitor_ref = make_ref(&table, 41);
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: monitor_ref.clone(),
                    observer: observer.clone(),
                    name: None,
                },
            )
            .expect("monitor selected port");
        let data = OwnedTerm::portable_atom(erly_symbols::Atom::known("opaque_port_data"));
        match table
            .set_port_data_owned(&port, data)
            .expect("selected port data")
        {
            SelectedPortDataSet::Stored(update) => {
                update.retire().expect("empty displaced data retires")
            }
            SelectedPortDataSet::Missing(_) => panic!("registered port remains live"),
        }

        table.fail_next_monitor_down_reservation = true;
        assert!(matches!(
            table.prepare_port_bang_close(&port, &owner),
            Err(PortIdentityError::Storage)
        ));
        assert_eq!(table.is_port_open(&port), Ok(true));
        assert!(
            table
                .guard_port_deliveries()
                .expect("delivery guard")
                .is_empty()
        );
        assert!(table.guard_monitor_downs().is_empty());

        let prepared = table
            .prepare_port_bang_close(&port, &owner)
            .expect("local selected identities")
            .expect("selected port remains live");
        assert_eq!(prepared.port(), &port);
        assert_eq!(prepared.links(), std::slice::from_ref(&owner));
        drop(prepared);
        assert_eq!(table.is_port_open(&port), Ok(true));

        let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        let mut prepared = table
            .prepare_port_bang_close(&port, &owner)
            .expect("local selected identities")
            .expect("selected port remains live");
        let acknowledgement = prepared.defer_closed_delivery();
        let (closed, _profiled) = prepared.commit(&normal);
        assert!(table.pending_port_deliveries.is_empty());
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            1
        );
        let (closed_port, closed_owner, port_data) = closed.into_parts();
        assert_eq!(closed_port, port);
        assert_eq!(closed_owner, owner);
        assert_eq!(
            port_data
                .as_ref()
                .and_then(OwnedTerm::as_portable_atom)
                .map(erly_symbols::Atom::as_str),
            Some("opaque_port_data")
        );
        drop(port_data);
        assert_eq!(table.is_port_open(&port), Ok(false));
        assert!(
            table
                .prepare_port_bang_close(&port, &owner)
                .expect("local selected identities")
                .is_none(),
            "a disappeared port cannot replay its close"
        );

        acknowledgement.commit(&mut table);
        assert_eq!(
            table.pending_port_delivery_credits.load(Ordering::Acquire),
            0
        );
        {
            let mut deliveries = table.guard_port_deliveries().expect("delivery guard");
            let delivery = deliveries
                .commit_front()
                .expect("one close acknowledgement");
            let (delivery_port, delivery_owner, _, owner_linked, message) = delivery.into_parts();
            assert_eq!(delivery_port, port);
            assert_eq!(delivery_owner, owner);
            assert!(!owner_linked);
            assert!(matches!(message, PortMessage::Closed));
            assert!(deliveries.is_empty());
        }

        let mut downs = table.guard_monitor_downs();
        let down = downs.commit_front().expect("one exact monitor DOWN");
        assert_eq!(down.mref, monitor_ref);
        assert_eq!(down.observer, observer);
        assert_eq!(
            down.reason
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("normal")
        );
        down.retire().expect("monitor reason retires contained");
        assert!(downs.is_empty());
    }

    #[test]
    fn selected_nonbusy_send_returns_its_source_without_waiting_for_host_io() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");

        let write = {
            let _guard = handle.enter();
            table.write_owned_return(
                &port,
                b"accepted".to_vec(),
                crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(
                    erly_symbols::Atom::known("immediate_return"),
                )),
            )
        };
        let Ok(write) = write else {
            panic!("nonbusy selected send is accepted")
        };
        assert!(!write.suspended);
        let crate::SelectedPortWriteOutcome::Return(
            dreamvm_resources::native_trap::SelectedTrapAdmission::Immediate(
                crate::SelectedPortWriteReturn::Owned(source),
            ),
        ) = write.outcome
        else {
            panic!("nonbusy selected send returns its source immediately")
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("immediate_return")
        );
        assert!(take_test_busy_suspends(&mut table).is_empty());

        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
    }

    #[test]
    fn selected_busy_suspend_reservation_failure_preserves_the_return_source() {
        use std::sync::atomic::Ordering;

        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let sender = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        table
            .get_mut(&port)
            .expect("selected port identity")
            .expect("selected port remains live")
            .busy
            .store(true, Ordering::Release);
        table.fail_next_busy_suspend_reservation = true;
        dreamvm_resources::async_bif::set_current_pid(sender);
        let result = table.write_owned_return(
            &port,
            b"not-accepted".to_vec(),
            crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(
                erly_symbols::Atom::known("return_source"),
            )),
        );
        dreamvm_resources::async_bif::clear_current_pid();

        let Err((_error, crate::SelectedPortWriteReturn::Owned(source))) = result else {
            panic!("reservation rejection returns the exact selected source")
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("return_source")
        );
        assert!(take_test_busy_suspends(&mut table).is_empty());
        assert_eq!(
            table
                .info_snapshot(&port)
                .expect("selected port identity")
                .expect("selected port remains live")
                .output_bytes,
            0,
            "the child-input write is not accepted before monitor storage exists"
        );
        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
    }

    #[test]
    fn selected_command_policy_samples_busy_once_and_preserves_nosuspend() {
        use std::sync::atomic::Ordering;

        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let sender = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        table
            .get_mut(&port)
            .expect("selected port identity")
            .expect("selected port remains live")
            .busy
            .store(true, Ordering::Release);

        let admission = table
            .write_owned_command_policy(
                &port,
                b"not-accepted".to_vec(),
                crate::ResidentPortCommandPolicy {
                    force: false,
                    nosuspend: true,
                },
            )
            .expect("nosuspend returns a scalar answer");
        assert!(matches!(
            admission,
            crate::ResidentPortCommandAdmission::Busy
        ));
        assert_eq!(
            table
                .info_snapshot(&port)
                .expect("selected port identity")
                .expect("selected port remains live")
                .output_bytes,
            0
        );
        assert!(take_test_busy_suspends(&mut table).is_empty());

        dreamvm_resources::async_bif::set_current_pid(sender.clone());
        let admission = {
            let _guard = handle.enter();
            table.write_owned_command_policy(
                &port,
                b"accepted-after-drain".to_vec(),
                crate::ResidentPortCommandPolicy::default(),
            )
        }
        .expect("ordinary busy command parks");
        dreamvm_resources::async_bif::clear_current_pid();
        let crate::ResidentPortCommandAdmission::Write(write) = admission else {
            panic!("ordinary busy command cannot return nosuspend")
        };
        assert!(write.suspended);
        assert!(matches!(
            write.outcome,
            crate::SelectedPortWriteOutcome::Command(
                dreamvm_resources::native_trap::SelectedTrapAdmission::Trap(_)
            )
        ));
        assert_eq!(
            take_test_busy_suspends(&mut table),
            vec![(sender, port.clone())]
        );

        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
    }

    #[test]
    fn selected_command_force_distinguishes_live_driver_from_dead_port() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner)
            .expect("register selected RAM-file port");
        let policy = crate::ResidentPortCommandPolicy {
            force: true,
            nosuspend: false,
        };

        assert!(matches!(
            table.write_owned_command_policy(&port, vec![2], policy),
            Err(crate::ResidentPortCommandError::Notsup)
        ));
        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
        assert!(matches!(
            table.write_owned_command_policy(&port, vec![2], policy),
            Err(crate::ResidentPortCommandError::Badarg)
        ));
    }

    #[test]
    fn selected_ram_command_rejection_returns_source_before_pending_accounting() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner)
            .expect("register selected RAM-file port");
        let port_id = table
            .require_local_port(&port)
            .expect("selected RAM-file identity");
        table
            .ram_files
            .get_mut(&port_id)
            .expect("selected RAM-file remains live")
            .0
            .fail_next_prepare_for_test(crate::ram_file::RamFilePrepareFault::Buffer);
        let mut command = vec![1_u8];
        command.extend_from_slice(&2_u32.to_be_bytes());
        command.extend_from_slice(b"not-installed");

        let result = table.write_owned_return(
            &port,
            command,
            crate::SelectedPortWriteReturn::Owned(OwnedTerm::portable_atom(
                erly_symbols::Atom::known("ram_return_source"),
            )),
        );
        let Err((_error, crate::SelectedPortWriteReturn::Owned(source))) = result else {
            panic!("selected RAM-file rejection returns its exact send source")
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("ram_return_source")
        );
        assert!(!table.has_pending_messages());
        assert_eq!(
            table
                .ram_files
                .get(&port_id)
                .expect("selected RAM-file remains live")
                .0
                .pending_len(),
            0
        );
        table
            .close_port(&port)
            .expect("selected RAM-file close")
            .expect("selected RAM-file remains live")
            .retire_port_data()
            .expect("selected RAM-file data retires contained");
    }

    #[test]
    fn selected_busy_suspend_guard_restores_the_uncommitted_front() {
        use std::sync::atomic::Ordering;

        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let sender = make_pid(&table, 2);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        table
            .get_mut(&port)
            .expect("selected port identity")
            .expect("selected port remains live")
            .busy
            .store(true, Ordering::Release);
        dreamvm_resources::async_bif::set_current_pid(sender.clone());
        let write = {
            let _guard = handle.enter();
            table.write(&port, b"accepted")
        };
        dreamvm_resources::async_bif::clear_current_pid();
        assert!(write.expect("selected busy write").suspended);
        let monitor_a = make_pid(&table, 3);
        let monitor_b = make_pid(&table, 4);

        {
            let mut guard = table.guard_busy_suspends();
            assert_eq!(guard.front(), Some(&(sender.clone(), port.clone())));
            assert!(!guard.front_recipients_frozen());
            guard.freeze_front_recipients(vec![monitor_a.clone(), monitor_b.clone()]);
            assert_eq!(guard.next_front_recipient(), Some(&monitor_a));
            guard.mark_front_recipient_delivered();
            assert!(!guard.front_complete());
        }
        {
            let mut guard = table.guard_busy_suspends();
            assert!(guard.front_recipients_frozen());
            assert_eq!(guard.next_front_recipient(), Some(&monitor_b));
            assert_eq!(guard.commit_front(), None);
            guard.mark_front_recipient_delivered();
            assert!(guard.front_complete());
            assert_eq!(guard.commit_front(), Some((sender, port.clone())));
            assert!(guard.is_empty());
        }

        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
    }

    #[test]
    fn selected_unlink_reservation_failure_preserves_the_owner_link() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("register selected port");

        table.fail_next_owner_unlink_reservation = true;
        assert!(matches!(
            table.prepare_port_unlink(&port, &owner),
            Err(PortIdentityError::Storage)
        ));
        assert!(table.owner_linked(&port).expect("selected port identity"));

        table
            .prepare_port_unlink(&port, &owner)
            .expect("reserved selected unlink")
            .commit();
        assert!(!table.owner_linked(&port).expect("selected port identity"));
        table
            .close_port(&port)
            .expect("selected port close")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
    }

    #[test]
    fn selected_owner_unlink_profiles_only_first_committed_removal() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let other = make_pid(&table, 2);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("open selected RAM port");

        drop(
            table
                .prepare_port_unlink(&port, &owner)
                .expect("local identities"),
        );
        assert!(table.owner_linked(&port).expect("live port"));
        assert!(table.selected_port_profile_front().is_none());
        assert!(
            !table
                .prepare_port_unlink(&port, &other)
                .expect("local identities")
                .commit()
        );
        assert!(table.selected_port_profile_front().is_none());

        assert!(
            table
                .prepare_port_unlink(&port, &owner)
                .expect("local identities")
                .commit()
        );
        assert!(!table.owner_linked(&port).expect("live port"));
        for expected in [true, false] {
            let edge = table.selected_port_profile_front().expect("unlink edge");
            assert_eq!(edge.port, port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }
        assert!(
            !table
                .prepare_port_unlink(&port, &owner)
                .expect("local identities")
                .commit()
        );
        assert!(table.selected_port_profile_front().is_none());
    }

    #[test]
    fn selected_monitor_reserves_before_target_half_commit() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table.register_ram_file(true, owner).expect("local owner");
        let mref = make_ref(&table, 7);

        table.fail_next_port_monitor_reservation = true;
        assert!(matches!(
            table.prepare_port_monitor(&port, &observer, &mref),
            Err(PortIdentityError::Storage)
        ));
        assert!(
            table
                .port_monitored_by(&port)
                .expect("local live port")
                .is_empty()
        );

        table
            .prepare_port_monitor(&port, &observer, &mref)
            .expect("local identities")
            .expect("live port")
            .commit(PortMonitor {
                mref: mref.clone(),
                observer: observer.clone(),
                name: None,
            });
        assert_eq!(
            table.port_monitored_by(&port).expect("local live port"),
            vec![observer]
        );
    }

    #[test]
    fn selected_port_slot_reservation_precedes_registration() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        table.fail_next_port_slot_reservation = true;
        assert_eq!(
            table.register_ram_file(true, owner.clone()),
            Err(PortIdentityError::Storage)
        );
        assert!(table.is_empty());
        let port = table
            .register_ram_file(true, owner)
            .expect("retry after reservation succeeds");
        assert_eq!(table.is_port_open(&port), Ok(true));
    }

    #[test]
    fn selected_open_identity_and_host_remain_private_until_commit() {
        let mut table = PortTable::with_vm_resources_and_id_generator_on_home(
            Arc::new(IoAccounting::new()),
            Arc::new(EnvStore::from_host()),
            PortIdGenerator::new(),
            VmIdentityDomain::new(),
            1,
        );
        let identity_domain = table.identity_domain.clone();
        let owner = make_pid(&table, 1);
        let live_on_sibling = table.id_generator();
        table.set_max_ports(1);
        assert_eq!(live_on_sibling.selected_max_ports(), 1);

        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::RamFile {
                    parallelism: false,
                    binary_mode: true,
                    name: "ram_file_drv".to_owned(),
                },
                owner.clone(),
            )
            .expect("reserve selected open identity");
        let unpublished = identity.port().clone();
        let unpublished_key = unpublished
            .local_parts(&identity.table.identity_domain)
            .expect("reserved port is local");
        assert_eq!(identity.table.is_port_open(&unpublished), Ok(false));
        assert!(!live_on_sibling.selected_port_is_live(unpublished_key));
        assert_eq!(live_on_sibling.selected_port_count(), 0);
        assert!(
            live_on_sibling
                .selected_port_identities()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            live_on_sibling.selected_port_home(&unpublished, &identity.table.identity_domain),
            None
        );
        assert!(matches!(
            live_on_sibling.reserve_selected_port_live(0),
            Err(crate::ResidentPortOpenError::SystemLimit)
        ));
        let detached = identity.detach();
        let mut same_home_sibling = PortTable::with_vm_resources_and_id_generator_on_home(
            Arc::new(IoAccounting::new()),
            Arc::new(EnvStore::from_host()),
            table.id_generator(),
            identity_domain.clone(),
            1,
        );
        let detached = detached
            .attach(&mut same_home_sibling)
            .err()
            .expect("Home equality cannot consume another table's reservation");
        assert_eq!(
            table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
            1
        );
        assert!(table.at_port_limit());
        drop(detached);
        assert_eq!(
            table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
            0
        );
        assert_eq!(table.is_port_open(&unpublished), Ok(false));
        assert!(!live_on_sibling.selected_port_is_live(unpublished_key));
        assert_eq!(live_on_sibling.selected_port_count(), 0);
        assert!(
            live_on_sibling
                .selected_port_identities()
                .unwrap()
                .is_empty()
        );

        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::RamFile {
                    parallelism: true,
                    binary_mode: true,
                    name: "ram_file_drv extra".to_owned(),
                },
                owner,
            )
            .expect("reserve retry identity");
        let port = identity.port().clone();
        let key = port
            .local_parts(&identity.table.identity_domain)
            .expect("prepared port is local");
        let prepared = identity
            .prepare_host(&local_handle())
            .expect("prepare in-VM host");
        assert_eq!(prepared.table.is_port_open(&port), Ok(false));
        assert!(!live_on_sibling.selected_port_is_live(key));
        assert_eq!(
            live_on_sibling.selected_port_home(&port, &identity_domain),
            None
        );
        assert_eq!(live_on_sibling.selected_port_count(), 0);
        assert!(
            live_on_sibling
                .selected_port_identities()
                .unwrap()
                .is_empty()
        );
        let completed = prepared.detach();
        let completed = completed
            .attach(&mut same_home_sibling)
            .err()
            .expect("the completed host remains attached to its exact table");
        let prepared = completed
            .attach(&mut table)
            .unwrap_or_else(|_| panic!("the original table rejoins its completed host"));
        assert_eq!(prepared.commit(), port);
        assert_eq!(
            table.open_slot_credits[SelectedPortSlotKind::Ram as usize].load(Ordering::Acquire),
            0
        );
        assert_eq!(table.is_port_open(&port), Ok(true));
        assert!(live_on_sibling.selected_port_is_live(key));
        assert_eq!(
            live_on_sibling.selected_port_home(&port, &identity_domain),
            Some(1)
        );
        let foreign_domain = VmIdentityDomain::new();
        let foreign = foreign_domain
            .mint_port(key)
            .expect("equal wire Port in another VM");
        assert_eq!(
            live_on_sibling.selected_port_home(&foreign, &table.identity_domain),
            None
        );
        assert_eq!(
            live_on_sibling.selected_port_home(&foreign, &foreign_domain),
            None
        );
        assert_eq!(live_on_sibling.selected_port_count(), 1);
        assert_eq!(
            live_on_sibling
                .selected_port_identities()
                .unwrap()
                .as_slice(),
            std::slice::from_ref(&port)
        );
        assert_eq!(table.vm_port_count(), 1);
        assert!(matches!(
            live_on_sibling.reserve_selected_port_live(0),
            Err(crate::ResidentPortOpenError::SystemLimit)
        ));
        table.set_max_ports(0);
        assert_eq!(table.is_port_open(&port), Ok(true));
        let info = table
            .selected_info_snapshot(key, Some(crate::ResidentPortInfoItem::Name))
            .expect("port-info snapshot")
            .expect("committed RAM-file slot");
        assert_eq!(info.name.as_deref(), Some("ram_file_drv extra"));
        assert!(info.parallelism);
        assert_eq!(live_on_sibling.selected_port_parallelism(key), Some(true));
        let closed = table
            .close_port(&port)
            .expect("selected port close")
            .expect("live selected port");
        assert!(!live_on_sibling.selected_port_is_live(key));
        assert_eq!(live_on_sibling.selected_port_count(), 0);
        assert!(
            live_on_sibling
                .selected_port_identities()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            live_on_sibling.selected_port_home(&port, &table.identity_domain),
            None
        );
        assert_eq!(
            live_on_sibling.selected_port_name_home(&port, &table.identity_domain),
            Some(table.original_home())
        );
        assert!(
            live_on_sibling
                .selected_port_links(key)
                .expect("qualified Closing identity")
                .is_empty()
        );
        table.set_max_ports(1);
        assert!(matches!(
            live_on_sibling.reserve_selected_port_live(0),
            Err(crate::ResidentPortOpenError::SystemLimit)
        ));
        closed
            .retire_port_data()
            .expect("same exact cleanup token retires the Closing row");
        assert_eq!(
            live_on_sibling.selected_port_name_home(&port, &table.identity_domain),
            None
        );
        let reservation = live_on_sibling
            .reserve_selected_port_live(0)
            .expect("close releases the shared admission seat");
        drop(reservation);
    }

    #[test]
    fn selected_inet_driver_slot_is_private_until_commit_and_closes_with_owner() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::InetDriver {
                    parallelism: false,
                    protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                    binary_mode: true,
                    name: "tcp_inet extra".to_owned(),
                },
                owner.clone(),
            )
            .expect("reserve linked driver slot");
        let port = identity.port().clone();
        assert!(!identity.table.is_port_open(&port).expect("local port"));
        let prepared = identity
            .prepare_host(&local_handle())
            .expect("create unopened driver descriptor");
        assert!(
            !prepared
                .table
                .is_port_open(&port)
                .expect("unpublished port")
        );
        assert_eq!(prepared.commit(), port);
        let key = port
            .local_parts(&table.identity_domain)
            .expect("selected port belongs to its table");
        let info = table
            .selected_info_snapshot(key, Some(crate::ResidentPortInfoItem::Name))
            .expect("port-info snapshot")
            .expect("committed linked driver slot");
        assert_eq!(info.name.as_deref(), Some("tcp_inet extra"));
        assert!(table.is_port_open(&port).expect("local port"));
        let mut profile = table
            .prepare_selected_trace_port_batch(vec![(port.clone(), vec![131, 97, 1])])
            .expect("a live linked inet Port accepts one profile ETF route");
        assert_eq!(profile.commit_next(&mut table), Some(false));
        assert!(
            table.is_port_open(&port).expect("local port"),
            "unconnected driver output does not close the live Port"
        );

        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));
        let prepared = table
            .prepare_port_close(&port)
            .expect("local original Port")
            .expect("live original Port");
        let (closed, _) = prepared.commit(&reason);
        assert_eq!(closed.port, port);
        closed.retire_port_data().expect("original sources retire");
        assert!(!table.is_port_open(&port).expect("local port"));
    }

    #[test]
    fn selected_inet_open_control_commits_only_after_reply_installation() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let journal = Arc::clone(&table.profile_activity);
        let owner = make_pid(&table, 1);
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::InetDriver {
                    parallelism: false,
                    protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                    binary_mode: true,
                    name: "tcp_inet".to_owned(),
                },
                owner,
            )
            .expect("reserve linked driver");
        let port = identity.port().clone();
        identity
            .prepare_host(&local_handle())
            .expect("start unopened descriptor")
            .commit();
        let port_id = table.require_local_port(&port).expect("local port");
        let open = 0x03f1_a300 + 1;
        let name = 0x03f1_a300 + 5;
        let setopts = 0x03f1_a300 + 7;
        let gettype = 0x03f1_a300 + 15;
        let getstatus = 0x03f1_a300 + 16;

        let unopened_status = table
            .prepare_inet_driver_control(&port, getstatus, &[255])
            .expect("prepare unopened status")
            .expect("inet control");
        assert_eq!(unopened_status.reply_bytes(), &[1, 0, 0, 0, 0]);
        assert!(journal.front().is_none());
        assert!(unopened_status.commit());
        let active = table.selected_port_profile_front().expect("active edge");
        assert_eq!(active.port, port);
        assert!(active.active);
        table.selected_port_profile_pop();
        let inactive = table.selected_port_profile_front().expect("inactive edge");
        assert_eq!(inactive.port, port);
        assert!(!inactive.active);
        assert!(active.sequence < inactive.sequence);
        table.selected_port_profile_pop();

        let unopened_type = table
            .prepare_inet_driver_control(&port, gettype, &[255])
            .expect("prepare unopened type")
            .expect("inet control");
        assert_eq!(unopened_type.reply_bytes(), b"\0einval");
        unopened_type.commit();

        let unopened_name = table
            .prepare_inet_driver_control(&port, name, &[])
            .expect("prepare unopened name")
            .expect("inet control");
        assert_eq!(unopened_name.reply_bytes(), b"\0ebadf");
        unopened_name.commit();

        let options = [24, 0, 0, 0, 1, 20, 0, 0, 0, 0, 255];
        let dropped_options = table
            .prepare_inet_driver_control(&port, setopts, &options)
            .expect("prepare local options")
            .expect("inet control");
        assert_eq!(dropped_options.reply_bytes(), &[1]);
        drop(dropped_options);
        assert_eq!(table.inet_drivers[&port_id].0.local_options().mode, 0);
        let prepared_options = table
            .prepare_inet_driver_control(&port, setopts, &options)
            .expect("retry local options")
            .expect("inet control");
        assert_eq!(prepared_options.reply_bytes(), &[1]);
        prepared_options.commit();
        let installed_options = table.inet_drivers[&port_id].0.local_options();
        assert_eq!(installed_options.mode, 1);
        assert_eq!(installed_options.buffer, 1);

        let bad_later_option = [24, 0, 0, 0, 0, 255, 0, 0, 0, 0];
        let prepared_bad = table
            .prepare_inet_driver_control(&port, setopts, &bad_later_option)
            .expect("prepare prefix and invalid option")
            .expect("inet control");
        assert_eq!(prepared_bad.reply_bytes(), b"\0einval");
        prepared_bad.commit();
        assert_eq!(table.inet_drivers[&port_id].0.local_options().mode, 0);

        let getopts = 0x03f1_a300 + 8;
        let readback = table
            .prepare_inet_driver_control(&port, getopts, &[24, 20, 24])
            .expect("prepare local getopts")
            .expect("inet control");
        assert_eq!(
            readback.reply_bytes(),
            &[1, 24, 0, 0, 0, 0, 20, 0, 0, 0, 1, 24, 0, 0, 0, 0]
        );
        readback.commit();
        let invalid_getopts = table
            .prepare_inet_driver_control(&port, getopts, &[24, 255])
            .expect("prepare invalid getopts")
            .expect("inet control");
        assert_eq!(invalid_getopts.reply_bytes(), b"\0einval");
        invalid_getopts.commit();

        let unopened_bind = table
            .prepare_inet_bind_request(&port, &[3, 0, 0])
            .expect("local port")
            .expect("inet driver");
        assert!(matches!(
            &unopened_bind,
            Err(dreamvm_bif_inet::InetDriverBindError::BadPort)
        ));
        assert_eq!(
            selected_inet_bind_reply(unopened_bind.map(|_| 0)).expect("private bind reply"),
            b"\0exbadport"
        );
        assert!(matches!(
            table
                .prepare_inet_listen_request(&port, &[0, 5])
                .expect("local port")
                .expect("inet driver"),
            Err(InetDriverListenError::BadPort)
        ));
        let short_bind = table
            .prepare_inet_bind_request(&port, &[3])
            .expect("local port")
            .expect("inet driver");
        assert!(matches!(
            short_bind,
            Err(dreamvm_bif_inet::InetDriverBindError::Invalid)
        ));

        let malformed = table
            .prepare_inet_driver_control(&port, open, &[1])
            .expect("prepare malformed reply")
            .expect("inet control");
        assert_eq!(malformed.reply_bytes(), b"\0einval");
        malformed.commit();
        assert!(!table.inet_drivers[&port_id].0.has_socket());

        let dropped = table
            .prepare_inet_driver_control(&port, open, &[1, 1, 1])
            .expect("prepare socket")
            .expect("inet control");
        assert_eq!(dropped.reply_bytes(), &[1]);
        drop(dropped);
        assert!(!table.inet_drivers[&port_id].0.has_socket());
        let still_unopened_type = table
            .prepare_inet_driver_control(&port, gettype, &[])
            .expect("prepare type after dropped open")
            .expect("inet control");
        assert_eq!(still_unopened_type.reply_bytes(), b"\0einval");
        still_unopened_type.commit();

        let prepared = table
            .prepare_inet_driver_control(&port, open, &[1, 1, 1])
            .expect("retry socket")
            .expect("inet control");
        assert_eq!(prepared.reply_bytes(), &[1]);
        prepared.commit();
        assert!(table.inet_drivers[&port_id].0.has_socket());
        let open_status = table
            .prepare_inet_driver_control(&port, getstatus, &[])
            .expect("prepare opened status")
            .expect("inet control");
        assert_eq!(open_status.reply_bytes(), &[1, 0, 0, 0, 1]);
        open_status.commit();
        assert!(matches!(
            table
                .prepare_inet_listen_request(&port, &[])
                .expect("local port")
                .expect("inet driver"),
            Err(InetDriverListenError::Invalid)
        ));
        let open_type = table
            .prepare_inet_driver_control(&port, gettype, &[255])
            .expect("prepare opened type")
            .expect("inet control");
        assert_eq!(open_type.reply_bytes(), &[1, 0, 0, 0, 1, 0, 0, 0, 1]);
        open_type.commit();

        let unbound_name = table
            .prepare_inet_driver_control(&port, name, &[255])
            .expect("prepare unbound name")
            .expect("inet control");
        assert_eq!(unbound_name.reply_bytes(), &[1, 1, 0, 0, 0, 0, 0, 0]);
        unbound_name.commit();

        let parsed_bind = table
            .prepare_inet_bind_request(&port, &[3, 0, 0])
            .expect("local port")
            .expect("inet driver")
            .expect("valid bind address");
        assert_eq!(parsed_bind.requested_port(), 0);
        assert_eq!(parsed_bind.socket_generation(), 1);
        assert_eq!(
            parsed_bind.address().as_socket(),
            Some(std::net::SocketAddr::from(([0, 0, 0, 0], 0)))
        );
        assert_eq!(
            selected_inet_bind_reply(Ok(1234)).expect("bound-port reply"),
            &[1, 4, 210]
        );

        let repeated = table
            .prepare_inet_driver_control(&port, open, &[1, 1, 1])
            .expect("prepare repeated-open reply")
            .expect("inet control");
        assert_eq!(repeated.reply_bytes(), b"\0exbadseq");
        repeated.commit();
        let empty_options = table
            .prepare_inet_driver_control(&port, setopts, &[])
            .expect("prepare empty options")
            .expect("inet control");
        assert_eq!(empty_options.reply_bytes(), &[1]);
        empty_options.commit();

        let bound_port = match table
            .bind_inet_driver_after_admission(&port, &parsed_bind)
            .expect("same port identity")
            .expect("inet driver")
        {
            dreamvm_bif_inet::InetDriverBindEffectResult::Finished(Ok(port)) => port,
            _ => panic!("first bind of an open IPv4 socket must succeed"),
        };
        assert_ne!(bound_port, 0);
        let reply = selected_inet_bind_reply(Ok(bound_port)).expect("bound reply bytes");
        assert_eq!(&reply[..1], &[1]);
        assert_eq!(&reply[1..], &bound_port.to_be_bytes());
        assert_eq!(
            SelectedInetBindReply::from_result(Err(InetDriverBindError::Host(
                std::io::Error::from_raw_os_error(i32::MIN),
            )))
            .as_bytes(),
            b"\0errno_-2147483648",
        );
        let bound_name = table
            .prepare_inet_driver_control(&port, name, &[])
            .expect("prepare bound name")
            .expect("inet control");
        assert_eq!(
            bound_name.reply_bytes(),
            &[1, 1, reply[1], reply[2], 0, 0, 0, 0]
        );
        bound_name.commit();

        let listen = table
            .prepare_inet_listen_request(&port, &[0, 5])
            .expect("local port")
            .expect("inet driver")
            .expect("valid unsigned backlog");
        assert_eq!(listen.backlog(), 5);
        assert_eq!(listen.socket_generation(), 1);
        assert!(matches!(
            table
                .listen_inet_driver_after_admission(&port, &listen)
                .expect("local port"),
            Some(InetDriverListenEffectResult::Finished(Ok(())))
        ));
        let listening_status = table
            .prepare_inet_driver_control(&port, getstatus, &[])
            .expect("prepare listening status")
            .expect("inet control");
        assert_eq!(listening_status.reply_bytes(), &[1, 0, 0, 0, 9]);
        listening_status.commit();

        let mut udp_stream = dreamvm_bif_inet::InetDriverPort::new(
            dreamvm_bif_inet::InetDriverProtocol::Udp,
            "udp_inet".to_owned(),
            true,
        );
        assert_eq!(udp_stream.local_status_reply(), [1, 0, 0, 0, 0]);
        udp_stream
            .prepare_open(&[1, 1, 0])
            .expect("OTP udp driver permits a generic stream socket")
            .commit();
        assert_eq!(
            udp_stream.local_type_reply(),
            Some([1, 0, 0, 0, 1, 0, 0, 0, 1])
        );
        assert_eq!(udp_stream.local_status_reply(), [1, 0, 0, 0, 1]);
        assert!(matches!(
            udp_stream.prepare_listen_request(&[0, 5]),
            Err(InetDriverListenError::BadPort)
        ));
    }

    #[test]
    fn selected_inet_admitted_callback_retains_activity_across_effect() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::InetDriver {
                    parallelism: false,
                    protocol: dreamvm_bif_inet::InetDriverProtocol::Tcp,
                    binary_mode: true,
                    name: "tcp_inet".to_owned(),
                },
                owner,
            )
            .expect("reserve linked inet driver");
        let port = identity.port().clone();
        identity
            .prepare_host(&local_handle())
            .expect("start unopened driver")
            .commit();

        drop(
            table
                .prepare_inet_driver_callback_activity(&port)
                .expect("live Port")
                .expect("inet driver"),
        );
        assert!(table.selected_port_profile_front().is_none());

        let admitted = table
            .prepare_inet_driver_callback_activity(&port)
            .expect("live Port")
            .expect("inet driver")
            .start();
        let active = table.selected_port_profile_front().expect("active edge");
        assert_eq!(active.port, port);
        assert!(active.active);
        table.selected_port_profile_pop();
        assert!(table.selected_port_profile_front().is_none());
        assert!(admitted.finish());
        let inactive = table.selected_port_profile_front().expect("inactive edge");
        assert_eq!(inactive.port, port);
        assert!(!inactive.active);
        assert!(active.sequence < inactive.sequence);
        table.selected_port_profile_pop();
        assert!(table.selected_port_profile_front().is_none());
    }

    #[test]
    fn selected_link_publication_joins_caller_close_snapshot() {
        let domain = VmIdentityDomain::new();
        let mut processes = dreamvm_process::ProcessTable::new_in_domain(
            Arc::new(dreamvm_atom_table::AtomTable::new(1024)),
            domain.clone(),
        );
        let mut spawn = || {
            processes
                .reserve_direct_process(dreamvm_process::SpawnOpts::default())
                .expect("original process reservation")
                .publish(&mut processes)
        };
        let owner = spawn();
        let before_close = spawn();
        let after_close = spawn();
        let directory = processes.pid_directory_handle();
        let before_generation = directory.directory_generation(&before_close).unwrap();
        let after_generation = directory.directory_generation(&after_close).unwrap();
        let mut table = PortTable::new(domain);
        let port = table.register_ram_file(true, owner).unwrap();

        let prepared = table
            .prepare_port_link(&port, &before_close)
            .unwrap()
            .unwrap();
        assert!(
            directory
                .with_port_link_publication(&before_close, before_generation, || prepared.commit())
                .is_some()
        );
        let closing = directory
            .claim_resident_close(&before_close, before_generation)
            .unwrap()
            .expect("original close claim");
        assert_eq!(
            table.linked_ports_for_owner(&before_close).unwrap(),
            vec![port.clone()],
            "the original close snapshot includes an earlier accepted endpoint"
        );
        drop(closing);
        processes.remove_process_halted(&before_close);

        let mut prepared = Some(
            table
                .prepare_port_link(&port, &after_close)
                .unwrap()
                .unwrap(),
        );
        let closing = directory
            .claim_resident_close(&after_close, after_generation)
            .unwrap()
            .expect("original close precedes endpoint admission");
        assert!(
            directory
                .with_port_link_publication(&after_close, after_generation, || prepared
                    .take()
                    .unwrap()
                    .commit())
                .is_none()
        );
        assert!(
            prepared.is_some(),
            "refusal preserves the original reserved source"
        );
        drop(prepared);
        assert!(
            table
                .linked_ports_for_owner(&after_close)
                .unwrap()
                .is_empty(),
            "Closing cannot acquire an endpoint after its terminal snapshot"
        );
        drop(closing);
        processes.remove_process_halted(&after_close);
    }

    #[test]
    fn selected_port_connect_profiles_only_committed_owner_changes() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sessions = Arc::new(std::sync::RwLock::new(
            dreamvm_trace::registry::SessionMap::default(),
        ));
        let observer_sessions = Arc::clone(&sessions);
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                assert!(
                    observer_sessions.try_write().is_ok(),
                    "connect observer runs outside trace guard"
                );
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let first = make_pid(&table, 1);
        let second = make_pid(&table, 2);
        let port = table
            .register_ram_file(true, first.clone())
            .expect("open selected RAM port");

        drop(
            table
                .prepare_port_connect(&port, second.clone())
                .expect("local identities")
                .expect("live port"),
        );
        assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
        assert_eq!(table.linked_processes(&port).unwrap(), vec![first.clone()]);
        assert!(table.selected_port_profile_front().is_none());

        let prepared = table
            .prepare_port_connect(&port, second.clone())
            .expect("local identities")
            .expect("live port");
        let guard = sessions.write().expect("original trace association guard");
        let committed = prepared
            .commit_canonical(&mut table)
            .unwrap_or_else(|_| panic!("live RAM owner commit"));
        assert!(table.selected_port_profile_front().is_none());
        drop(guard);
        let outcome = committed.finish_callbacks();
        assert!(outcome.accepted && outcome.linked && outcome.profiled);
        assert!(outcome.incident.is_none());
        assert_eq!(table.owner_snapshot(&port), Ok(Some(second.clone())));
        assert_eq!(
            table.linked_processes(&port).unwrap(),
            vec![first.clone(), second.clone()]
        );
        assert_eq!(
            table.linked_ports_for_owner(&first).unwrap(),
            vec![port.clone()]
        );
        assert_eq!(
            table.linked_ports_for_owner(&second).unwrap(),
            vec![port.clone()]
        );
        for expected in [true, false] {
            let edge = table.selected_port_profile_front().expect("connect edge");
            assert_eq!(edge.port, port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }

        let prepared = table
            .prepare_port_bang_connect(&port, &second, first.clone())
            .expect("local identities")
            .expect("live old owner");
        let outcome = prepared
            .commit_canonical(&mut table)
            .unwrap_or_else(|_| panic!("live RAM owner commit"))
            .finish_callbacks();
        assert!(outcome.accepted && !outcome.linked && outcome.profiled);
        assert!(outcome.incident.is_none());
        assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
        for expected in [true, false] {
            let edge = table
                .selected_port_profile_front()
                .expect("bang connect edge");
            assert_eq!(edge.port, port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }
        assert!(table.selected_port_profile_front().is_none());
        assert_eq!(table.pending_port_deliveries.len(), 1);
        assert_eq!(
            table.linked_processes(&port).unwrap(),
            vec![first.clone(), second.clone()]
        );
        let third = make_pid(&table, 3);
        let key = port.local_parts(&table.identity_domain).unwrap();
        table
            .id_gen
            .prepare_selected_port_link(key, &port, &third)
            .unwrap()
            .commit();
        let mut transfer = table
            .prepare_classic_owner_link_transfer(&port, &first, &second)
            .unwrap();
        assert!(!transfer.commit_with_owner(&mut || false));
        assert_eq!(table.owner_snapshot(&port), Ok(Some(first.clone())));
        assert_eq!(
            table.linked_processes(&port).unwrap(),
            vec![first.clone(), second.clone(), third.clone()]
        );
        assert!(transfer.commit_with_owner(&mut || {
            table.ram_files.get_mut(&key).unwrap().2 = second.clone();
            true
        }));
        drop(transfer);
        assert_eq!(table.owner_snapshot(&port), Ok(Some(second.clone())));
        assert_eq!(
            table.linked_processes(&port).unwrap(),
            vec![second.clone(), third.clone()]
        );
        table
            .id_gen
            .prepare_selected_port_link(key, &port, &first)
            .unwrap()
            .commit();
        table.prepare_port_unlink(&port, &second).unwrap().commit();
        table.prepare_port_unlink(&port, &third).unwrap().commit();
        assert_eq!(table.linked_processes(&port).unwrap(), vec![first.clone()]);
        let sibling = PortTable::with_vm_resources_and_id_generator(
            Arc::clone(&table.io_accounting),
            Arc::clone(&table.environment),
            table.id_generator(),
            table.identity_domain.clone(),
        );
        assert_eq!(sibling.linked_ports_for_owner(&first).unwrap(), vec![port]);
        assert!(sibling.linked_ports_for_owner(&second).unwrap().is_empty());
    }

    #[test]
    fn selected_port_info_activity_requires_live_port_and_terminal_commit() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner)
            .expect("open selected RAM port");
        drop(
            table
                .prepare_port_info_activity(&port)
                .expect("local port")
                .expect("live port"),
        );
        assert!(table.selected_port_profile_front().is_none());

        let activity = table
            .prepare_port_info_activity(&port)
            .expect("local port")
            .expect("live port");
        assert!(activity.commit());
        for expected in [true, false] {
            let edge = table.selected_port_profile_front().expect("info edge");
            assert_eq!(edge.port, port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }

        let closed = table
            .close_port(&port)
            .expect("local port")
            .expect("live port");
        closed.retire_port_data().expect("empty port data retires");
        while table.selected_port_profile_front().is_some() {
            table.selected_port_profile_pop();
        }
        assert!(
            table
                .prepare_port_info_activity(&port)
                .expect("local port")
                .is_none()
        );
        assert!(table.selected_port_profile_front().is_none());
    }

    #[test]
    fn selected_port_close_profiles_only_committed_driver_exit() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let port = table
            .register_ram_file(true, owner.clone())
            .expect("open selected RAM port");
        let normal = OwnedTerm::portable_atom(erly_symbols::Atom::known("normal"));

        drop(
            table
                .prepare_port_close(&port)
                .expect("local port")
                .expect("live port"),
        );
        assert_eq!(table.is_port_open(&port), Ok(true));
        assert!(table.selected_port_profile_front().is_none());

        let (closed, captured) = table
            .prepare_port_close(&port)
            .expect("local port")
            .expect("live port")
            .commit(&normal);
        assert!(captured);
        closed.retire_port_data().expect("empty port data retires");
        for expected in [true, false] {
            let edge = table.selected_port_profile_front().expect("close edge");
            assert_eq!(edge.port, port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }

        let bang_port = table
            .register_ram_file(true, owner.clone())
            .expect("open second RAM port");
        let (closed, captured) = table
            .prepare_port_bang_close(&bang_port, &owner)
            .expect("local port and pid")
            .expect("live owner")
            .commit(&normal);
        assert!(captured);
        closed.retire_port_data().expect("empty port data retires");
        for expected in [true, false] {
            let edge = table
                .selected_port_profile_front()
                .expect("bang close edge");
            assert_eq!(edge.port, bang_port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }
        assert_eq!(table.pending_port_deliveries.len(), 1);

        // Both notifications unwind after their actual journal publication.
        // Close must still withdraw the port, and inactive notification must
        // wait for explicit source retirement after the table loan has ended.
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        struct PanickingWake(
            Arc<AtomicUsize>,
            Arc<std::sync::RwLock<dreamvm_trace::registry::SessionMap>>,
        );
        impl std::task::Wake for PanickingWake {
            fn wake(self: Arc<Self>) {
                assert!(
                    self.1.try_write().is_ok(),
                    "close observer runs after the original trace guard ends"
                );
                let phase = self.0.fetch_add(1, Ordering::SeqCst);
                std::panic::panic_any(if phase == 0 {
                    "activation"
                } else {
                    "retirement"
                });
            }
        }
        let sessions = Arc::new(std::sync::RwLock::new(
            dreamvm_trace::registry::SessionMap::default(),
        ));
        let waker = std::task::Waker::from(Arc::new(PanickingWake(
            Arc::clone(&wakes),
            Arc::clone(&sessions),
        )));
        let mut context = std::task::Context::from_waker(&waker);
        let live_observers = Arc::new(AtomicUsize::new(0));
        table.id_generator().bind_selected_port_close_observer({
            let live_observers = Arc::clone(&live_observers);
            let sessions = Arc::clone(&sessions);
            Arc::new(move |_| {
                assert!(
                    sessions.try_write().is_ok(),
                    "Live close observer runs after the original trace guard ends"
                );
                live_observers.fetch_add(1, Ordering::SeqCst);
                std::panic::panic_any("live_observer");
            })
        });
        table.bind_selected_port_profile_timestamp(
            Arc::new(|| Some((0, dreamvm_trace::message::TraceTimestampSnapshot::None))),
            Arc::new(|_| {}),
        );
        let handle = local_handle();
        let failing_port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("observer OS port");
        let key = failing_port.local_parts(table.identity_domain()).unwrap();
        table.port_data.insert(
            key,
            OwnedTerm::portable_atom(erly_symbols::Atom::known("retained")),
        );
        let notify = Arc::clone(table.data_notify());
        let mut activation = Box::pin(Arc::clone(&notify).notified_owned());
        assert!(std::future::Future::poll(activation.as_mut(), &mut context).is_pending());
        let guard = sessions.write().expect("original trace guard");
        let mut closed = table
            .prepare_port_close(&failing_port)
            .unwrap()
            .unwrap()
            .commit_canonical(&normal);
        assert_eq!(table.is_port_open(&failing_port), Ok(false));
        assert_eq!(wakes.load(Ordering::SeqCst), 0);
        assert_eq!(live_observers.load(Ordering::SeqCst), 0);
        assert!(table.selected_port_profile_front().is_none());
        assert!(
            !closed
                .deferred_os_port
                .as_ref()
                .expect("same original driver retained")
                .closed
        );
        drop(guard);
        assert!(closed.finish_close_callbacks(&normal));
        assert!(closed.deferred_os_port.is_none());
        assert_eq!(
            live_observers.load(Ordering::SeqCst),
            1,
            "observer panic cannot skip the physical callback"
        );
        assert!(closed.finish_close_callbacks(&normal));
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "completed callbacks never replay"
        );
        assert_eq!(table.is_port_open(&failing_port), Ok(false));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert_eq!(
            live_observers.load(Ordering::SeqCst),
            1,
            "Live observer never replays"
        );
        drop(activation);
        // Canonical withdrawal can leave a data-drain wake permit after the
        // activation waiter has already fired. Consume that completed wake.
        let mut retirement = Box::pin(Arc::clone(&notify).notified_owned());
        if std::future::Future::poll(retirement.as_mut(), &mut context).is_ready() {
            retirement = Box::pin(notify.notified_owned());
        }
        assert!(std::future::Future::poll(retirement.as_mut(), &mut context).is_pending());
        let (_, _, sources) = closed.into_parts();
        assert!(sources.as_ref().is_some());
        let incident = sources
            .retire()
            .expect_err("first observer incident retained");
        assert_eq!(incident.downcast_ref::<&str>(), Some(&"activation"));
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        assert_eq!(live_observers.load(Ordering::SeqCst), 1);
        for expected in [true, false] {
            let edge = table
                .selected_port_profile_front()
                .expect("published despite wake panic");
            assert_eq!(edge.port, failing_port);
            assert_eq!(edge.active, expected);
            table.selected_port_profile_pop();
        }
    }

    #[test]
    fn selected_ip_tracer_open_delivery_and_close_share_one_port_identity() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::IpTracer {
                    parallelism: false,
                    listen_port: 0,
                    queue_size: 1,
                    fill_always: true,
                    name: "trace_ip_drv 0 1 2".to_string(),
                },
                owner.clone(),
            )
            .expect("reserve tracer identity");
        let port = identity.port().clone();
        let prepared = identity
            .prepare_host(&local_handle())
            .expect("bind selected listener");
        assert_eq!(prepared.table.is_port_open(&port), Ok(false));
        assert_eq!(prepared.commit(), port);
        assert_eq!(table.owner_snapshot(&port), Ok(Some(owner.clone())));
        assert!(table.ip_tracer_local_port(&port).unwrap().unwrap() > 0);
        assert_eq!(table.port_ids().collect::<Vec<_>>(), vec![port.clone()]);

        let encoded = vec![131, 97, 7];
        assert!(
            table
                .prepare_selected_encoded_ip_trace(&port, encoded)
                .unwrap()
                .expect("live selected tracer")
                .commit()
        );
        let skipped = table
            .identity_domain
            .mint_port(table.id_gen.next())
            .expect("unused local port identity");
        let rejected = vec![
            (port.clone(), vec![97, 9]),
            (skipped.clone(), vec![131, 97, 10]),
            (port.clone(), vec![131, 97, 8]),
        ];
        let (_error, restored) =
            match table.prepare_selected_encoded_ip_trace_batch(rejected.clone()) {
                Ok(_) => panic!("one invalid ETF frame rejects the full fanout"),
                Err(failure) => failure,
            };
        assert_eq!(restored, rejected);
        let queued = table
            .ip_tracers
            .values()
            .next()
            .expect("selected tracer remains open")
            .0
            .queued_record_count();
        assert_eq!(queued, 1, "refusal must not publish a prefix");
        let mut admitted = table
            .prepare_selected_encoded_ip_trace_batch(vec![
                (skipped, vec![131, 97, 10]),
                (port.clone(), vec![131, 97, 8]),
                (port.clone(), vec![131, 97, 9]),
            ])
            .expect("admit the complete valid batch");
        assert_eq!(admitted.commit_next(&mut table), Some(false));
        assert!(admitted.commit_next(&mut table).is_some());
        assert!(admitted.commit_next(&mut table).is_some());
        assert_eq!(admitted.commit_next(&mut table), None);
        let closed = table
            .close_port(&port)
            .expect("local selected close")
            .expect("live selected tracer");
        let (closed_port, closed_owner, data) = closed.into_parts();
        assert_eq!(closed_port, port);
        assert_eq!(closed_owner, owner);
        assert!(data.as_ref().is_none(), "no opaque port data was installed");
        assert!(
            data.is_some(),
            "the withdrawn IP driver remains owned until retirement"
        );
        data.retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        assert!(table.is_empty());
    }

    #[test]
    fn selected_ip_tracer_control_profiles_only_installed_reply() {
        use std::sync::atomic::AtomicU64;

        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::IpTracer {
                    parallelism: false,
                    listen_port: 0,
                    queue_size: 1,
                    fill_always: true,
                    name: "trace_ip_drv 0 1 2".to_owned(),
                },
                owner,
            )
            .expect("reserve selected tracer");
        let port = identity.port().clone();
        identity
            .prepare_host(&local_handle())
            .expect("bind selected listener")
            .commit();

        let rejected = table
            .prepare_tracer_control(&port, u32::from(b'p'))
            .expect("prepare live tracer")
            .expect("IP tracer control");
        assert_eq!(rejected.reply_bytes()[0], 0);
        drop(rejected);
        assert!(table.selected_port_profile_front().is_none());

        let prepared = table
            .prepare_tracer_control(&port, u32::from(b'p'))
            .expect("prepare live tracer")
            .expect("IP tracer control");
        assert_eq!(prepared.reply_bytes().len(), 3);
        assert!(prepared.commit());
        let active = table.selected_port_profile_front().expect("active edge");
        assert_eq!(active.port, port);
        assert!(active.active);
        table.selected_port_profile_pop();
        let inactive = table.selected_port_profile_front().expect("inactive edge");
        assert_eq!(inactive.port, port);
        assert!(!inactive.active);
        assert!(active.sequence < inactive.sequence);
        table.selected_port_profile_pop();
        assert!(table.selected_port_profile_front().is_none());

        let policy = crate::ResidentPortCommandPolicy {
            force: false,
            nosuspend: false,
        };
        let rejected = table
            .prepare_port_command_owned(&port, vec![1], policy)
            .expect("prepare arbitrary driver bytes");
        assert!(matches!(
            &rejected,
            SelectedPortCommandPreparation::Tracer(_)
        ));
        drop(rejected);
        assert!(table.selected_port_profile_front().is_none());
        assert_eq!(
            table
                .ip_tracers
                .values()
                .next()
                .unwrap()
                .0
                .queued_record_count(),
            0
        );

        let SelectedPortCommandPreparation::Tracer(prepared) = table
            .prepare_port_command_owned(&port, vec![1], policy)
            .expect("prepare arbitrary driver bytes")
        else {
            panic!("live IP tracer accepts arbitrary direct command bytes");
        };
        let (captured, sources) = prepared.commit(&mut table);
        assert!(captured);
        sources
            .retire()
            .expect("callback sources retire after the table loan");
        let active = table
            .selected_port_profile_front()
            .expect("output active edge");
        assert_eq!(active.port, port);
        assert!(active.active);
        table.selected_port_profile_pop();
        let inactive = table
            .selected_port_profile_front()
            .expect("output inactive edge");
        assert_eq!(inactive.port, port);
        assert!(!inactive.active);
        table.selected_port_profile_pop();
        assert_eq!(
            table
                .ip_tracers
                .values()
                .next()
                .unwrap()
                .0
                .queued_record_count(),
            1
        );
    }

    #[test]
    fn selected_mixed_trace_port_batch_restores_sources_and_orders_os_output() {
        use std::sync::atomic::AtomicU64;
        use std::time::{Duration, Instant};

        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let sequence = Arc::new(AtomicU64::new(0));
        table.bind_selected_port_profile_timestamp(
            Arc::new(move || {
                Some((
                    sequence.fetch_add(1, Ordering::Relaxed),
                    dreamvm_trace::message::TraceTimestampSnapshot::None,
                ))
            }),
            Arc::new(|_| {}),
        );
        let owner = make_pid(&table, 1);
        let mut config = cat_config();
        config.packet = crate::port::PacketMode::N1;
        let os = table
            .open_port(&config, owner.clone(), &handle)
            .expect("open packet-framed OS trace sink");
        let ram = table
            .register_ram_file(true, owner.clone())
            .expect("open RAM trace sink");
        let identity = table
            .prepare_selected_port_open(
                crate::ResidentPortOpen::IpTracer {
                    parallelism: false,
                    listen_port: 0,
                    queue_size: 4,
                    fill_always: true,
                    name: "trace_ip_drv 0 4 2".to_string(),
                },
                owner,
            )
            .expect("reserve IP trace sink");
        let ip = identity.port().clone();
        identity
            .prepare_host(&handle)
            .expect("bind IP trace sink")
            .commit();

        let too_large = vec![131; 256];
        let rejected = vec![
            (os.clone(), too_large),
            (ram.clone(), vec![131, 97, 1]),
            (ip.clone(), vec![131, 97, 2]),
        ];
        let (error, restored) = match table.prepare_selected_trace_port_batch(rejected.clone()) {
            Ok(_) => panic!("packet-one output length refuses the complete batch"),
            Err(failure) => failure,
        };
        assert_eq!(error, SelectedTracePortBatchError::InvalidPayload);
        assert_eq!(
            restored, rejected,
            "framed OS, RAM, and IP sources restore exactly"
        );
        assert_eq!(table.get(&os).unwrap().unwrap().queue_size(), 0);
        assert!(table.selected_port_profile_front().is_none());
        assert_eq!(
            table
                .ip_tracers
                .values()
                .next()
                .unwrap()
                .0
                .queued_record_count(),
            0
        );

        let mut batch = table
            .prepare_selected_trace_port_batch(vec![
                (os.clone(), vec![131, 97, 3]),
                (ram.clone(), vec![131, 97, 4]),
                (ip.clone(), vec![131, 97, 5]),
                (os.clone(), vec![131, 97, 6]),
            ])
            .expect("admit OS, RAM, and IP before any publication");
        assert!(table.selected_port_profile_front().is_none());
        assert_eq!(batch.commit_next(&mut table), Some(true));
        assert!(
            table
                .selected_port_profile_front()
                .is_some_and(|edge| edge.port == os && edge.active)
        );
        assert_eq!(batch.commit_next(&mut table), Some(true));
        assert_eq!(batch.commit_next(&mut table), Some(true));
        assert_eq!(batch.commit_next(&mut table), Some(true));
        assert_eq!(batch.commit_next(&mut table), None);
        assert_eq!(
            table
                .ip_tracers
                .values()
                .next()
                .unwrap()
                .0
                .queued_record_count(),
            1
        );

        let deadline = Instant::now() + Duration::from_millis(500);
        let mut os_output = Vec::new();
        while os_output.len() < 2 && Instant::now() < deadline {
            for (port, _, message) in take_test_port_messages(&mut table) {
                assert_ne!(port, ram, "RAM unknown command replies to no one");
                if port == os
                    && let PortMessage::Data(bytes) = message
                {
                    os_output.push(bytes);
                }
            }
            if os_output.len() < 2 {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        assert_eq!(os_output, vec![vec![131, 97, 3], vec![131, 97, 6]]);

        let deadline = Instant::now() + Duration::from_millis(500);
        let mut activity = Vec::new();
        let mut ram_activity = Vec::new();
        let mut ip_activity = Vec::new();
        while Instant::now() < deadline {
            while let Some(edge) = table.selected_port_profile_front() {
                if edge.port == os {
                    activity.push(edge.active);
                } else if edge.port == ram {
                    ram_activity.push(edge.active);
                } else if edge.port == ip {
                    ip_activity.push(edge.active);
                }
                table.selected_port_profile_pop();
            }
            if activity.last() == Some(&false)
                && ram_activity.last() == Some(&false)
                && ip_activity.last() == Some(&false)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(activity.first(), Some(&true));
        assert_eq!(activity.last(), Some(&false));
        assert_eq!(ram_activity, vec![true, false]);
        assert_eq!(ip_activity, vec![true, false]);

        for port in [os, ram, ip] {
            table
                .close_port(&port)
                .expect("local trace sink")
                .expect("live trace sink")
                .retire_port_data()
                .expect("retire selected port data");
        }
    }

    #[test]
    fn selected_port_data_conserves_immutable_sources() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port = table
            .register_ram_file(true, make_pid(&table, 1))
            .expect("local owner");
        assert!(matches!(
            table.get_port_data_owned(&port).expect("local port"),
            Some(SelectedPortDataSnapshot::Undefined)
        ));

        table.fail_next_port_data_reservation = true;
        let rejected = OwnedTerm::portable_atom(erly_symbols::Atom::known("reserved"));
        let Err((PortIdentityError::Storage, rejected)) =
            table.set_port_data_owned(&port, rejected)
        else {
            panic!("first selected data insert must reserve before consuming its source");
        };
        assert_eq!(
            rejected.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("reserved")
        );
        assert!(matches!(
            table.get_port_data_owned(&port).expect("local port"),
            Some(SelectedPortDataSnapshot::Undefined)
        ));

        let first = OwnedTerm::portable_atom(erly_symbols::Atom::known("inet_tcp"));
        let update = match table.set_port_data_owned(&port, first).expect("local port") {
            SelectedPortDataSet::Stored(update) => update,
            SelectedPortDataSet::Missing(_) => panic!("live port rejected selected data"),
        };
        update.retire().expect("no displaced source");
        let SelectedPortDataSnapshot::Value(snapshot) = table
            .get_port_data_owned(&port)
            .expect("local port")
            .expect("live port")
        else {
            panic!("installed selected data became undefined");
        };
        assert_eq!(
            snapshot.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("inet_tcp")
        );

        let second = OwnedTerm::portable_atom(erly_symbols::Atom::known("inet_udp"));
        let update = match table
            .set_port_data_owned(&port, second)
            .expect("local port")
        {
            SelectedPortDataSet::Stored(update) => update,
            SelectedPortDataSet::Missing(_) => panic!("live port rejected replacement"),
        };
        update.retire().expect("displaced source retires contained");

        let missing = table
            .identity_domain()
            .mint_port(999_999)
            .expect("valid missing port");
        let source = OwnedTerm::portable_atom(erly_symbols::Atom::known("retained"));
        let SelectedPortDataSet::Missing(source) = table
            .set_port_data_owned(&missing, source)
            .expect("local missing identity")
        else {
            panic!("missing port consumed selected data");
        };
        assert_eq!(
            source.as_portable_atom().map(erly_symbols::Atom::as_str),
            Some("retained")
        );

        let closed = table
            .close_port(&port)
            .expect("local port")
            .expect("live port");
        let (closed_port, _owner, port_data) = closed.into_parts();
        assert_eq!(closed_port, port);
        assert_eq!(
            port_data
                .as_ref()
                .and_then(OwnedTerm::as_portable_atom)
                .map(erly_symbols::Atom::as_str),
            Some("inet_udp"),
            "close returns the exact opaque source for contained retirement"
        );
        drop(port_data);
    }

    #[test]
    fn selected_info_plan_owns_the_exact_monitored_by_cohort() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let first = make_pid(&table, 2);
        let second = make_pid(&table, 3);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        for (sequence, observer) in [(10, first.clone()), (11, second.clone())] {
            table
                .add_port_monitor(
                    &port,
                    PortMonitor {
                        mref: make_ref(&table, sequence),
                        observer,
                        name: None,
                    },
                )
                .expect("selected monitor identity");
        }

        let crate::ResidentPortBuildPlan::Info {
            snapshot,
            item,
            registered_name,
            monitored_by,
        } = table
            .selected_port_info_plan(&port, Some(crate::ResidentPortInfoItem::MonitoredBy), None)
            .expect("selected info plan")
        else {
            panic!("port info selects its destination build plan")
        };
        let snapshot = snapshot.expect("live selected info target");
        assert!(snapshot.name.is_none(), "unrequested name is not copied");
        assert_eq!(item, Some(crate::ResidentPortInfoItem::MonitoredBy));
        assert!(registered_name.is_none());
        assert_eq!(monitored_by, vec![first, second]);

        let crate::ResidentPortBuildPlan::Info {
            snapshot,
            monitored_by,
            ..
        } = table
            .selected_port_info_plan(&port, Some(crate::ResidentPortInfoItem::Name), None)
            .expect("selected name plan")
        else {
            panic!("port name selects its destination build plan")
        };
        assert_eq!(
            snapshot.expect("live selected name target").name.as_deref(),
            Some("/bin/cat")
        );
        assert!(
            monitored_by.is_empty(),
            "unrequested monitor identities are not copied"
        );

        drop(table.close_port(&port));
    }

    /// `demonitor(Ref, [flush])` must reach a DOWN that has already left the
    /// monitor set but has not yet been delivered: the window between the port's
    /// death and the scheduler's drain, where the DOWN is in neither the monitor
    /// set nor the observer's mailbox.
    #[test]
    fn flush_discards_a_queued_but_undelivered_down() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let mref = make_ref(&table, 1);
        let p = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: mref.clone(),
                    observer,
                    name: None,
                },
            )
            .expect("local identities");
        let _ = table.close_port(&p);

        // The monitor set is already empty, so the live-monitor teardown is a
        // no-op -- only the pending-queue sweep can catch this DOWN.
        assert!(
            table
                .remove_port_monitor(&p, &mref)
                .expect("local identities")
                .is_none()
        );
        assert!(
            table
                .discard_pending_monitor_down(&mref)
                .expect("local ref")
        );
        assert!(take_test_monitor_downs(&mut table).is_empty());
        assert!(
            !table
                .discard_pending_monitor_down(&mref)
                .expect("local ref"),
            "a second flush finds nothing left to discard"
        );
    }

    #[test]
    fn selected_flush_returns_the_exact_queued_down_source() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let first_ref = make_ref(&table, 1);
        let second_ref = make_ref(&table, 2);
        let port = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open selected port");
        for mref in [first_ref.clone(), second_ref.clone()] {
            table
                .add_port_monitor(
                    &port,
                    PortMonitor {
                        mref,
                        observer: observer.clone(),
                        name: None,
                    },
                )
                .expect("selected monitor identity");
        }
        let reason = OwnedTerm::portable_atom(erly_symbols::Atom::known("boom"));
        table
            .close_port_with_owned_reason(&port, &reason)
            .expect("local selected port")
            .expect("live selected port")
            .retire_port_data()
            .expect("closed port data retires contained");

        let removed = table
            .take_pending_monitor_down(&first_ref)
            .expect("local selected ref")
            .expect("queued selected DOWN");
        assert_eq!(removed.mref, first_ref);
        assert_eq!(
            removed
                .reason
                .as_portable_atom()
                .map(erly_symbols::Atom::as_str),
            Some("boom")
        );
        removed.retire().expect("selected DOWN retires contained");

        let mut remaining = table.guard_monitor_downs();
        let remaining = remaining.commit_front().expect("later DOWN remains");
        assert_eq!(remaining.mref, second_ref);
        remaining
            .retire()
            .expect("remaining DOWN retires contained");
        assert!(table.guard_monitor_downs().is_empty());
    }

    #[test]
    fn selected_demonitor_guard_distinguishes_active_and_pending_down() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let observer = make_pid(&table, 2);
        let port = table
            .register_ram_file(true, owner)
            .expect("selected ram port");
        let active_ref = make_ref(&table, 31);
        table
            .prepare_port_monitor(&port, &observer, &active_ref)
            .expect("local selected identities")
            .expect("selected port remains live")
            .commit(PortMonitor {
                mref: active_ref.clone(),
                observer: observer.clone(),
                name: None,
            });

        let active = table
            .prepare_port_demonitor(Some(&port), &active_ref, false)
            .expect("prepare active selected demonitor");
        assert!(active.was_active());
        assert!(active.commit().is_none());
        assert!(
            table
                .port_monitored_by(&port)
                .expect("selected port remains live")
                .is_empty()
        );

        let pending_ref = make_ref(&table, 32);
        table
            .prepare_port_monitor(&port, &observer, &pending_ref)
            .expect("local selected identities")
            .expect("selected port remains live")
            .commit(PortMonitor {
                mref: pending_ref.clone(),
                observer,
                name: None,
            });
        table
            .close_port_with_owned_reason(
                &port,
                &OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            )
            .expect("local selected port")
            .expect("selected port remains live")
            .retire_port_data()
            .expect("selected port data retires contained");
        assert!(
            table
                .has_pending_monitor_down(&pending_ref)
                .expect("selected ref remains local")
        );

        let pending = table
            .prepare_port_demonitor(None, &pending_ref, true)
            .expect("prepare queued selected demonitor");
        assert!(!pending.was_active());
        let down = pending.commit().expect("flush recovers exact queued DOWN");
        assert_eq!(down.mref, pending_ref);
        down.retire()
            .expect("selected queued DOWN retires contained");
        assert!(table.guard_monitor_downs().is_empty());
    }

    /// A demonitored observer is not drained on the subsequent port death.
    #[test]
    fn demonitored_observer_fires_no_down() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let p = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open");
        table
            .add_port_monitor(
                &p,
                PortMonitor {
                    mref: make_ref(&table, 1),
                    observer: make_pid(&table, 2),
                    name: None,
                },
            )
            .expect("local identities");
        assert!(
            table
                .remove_port_monitor(&p, &make_ref(&table, 1))
                .expect("local identities")
                .is_some()
        );
        assert!(take_test_monitor_downs(&mut table).is_empty());
    }

    #[test]
    fn open_and_close_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        assert!(table.is_empty());

        let port_id = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open_port");
        assert_eq!(table.len(), 1);

        let result = table.close_port(&port_id);
        let result = result.expect("local port");
        assert!(result.is_some(), "close_port must return Some");

        let (returned_id, returned_owner) = {
            let (port, owner, port_data) = result.unwrap().into_parts();
            drop(port_data);
            (port, owner)
        };
        assert_eq!(returned_id, port_id);
        assert_eq!(returned_owner, owner);
        assert!(table.is_empty());
    }

    #[test]
    fn close_port_unknown_id_returns_none() {
        let mut table = PortTable::new(VmIdentityDomain::new());
        let unknown = table
            .identity_domain()
            .mint_port(9999)
            .expect("valid test port");
        let result = table.close_port(&unknown).expect("local port");
        assert!(result.is_none());
    }

    #[test]
    fn opening_rejects_nonlocal_owner_without_allocating_a_port() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let local = make_pid(&table, 1);
        let external = DreamPid::external(local.to_erly());
        let other_domain = VmIdentityDomain::new();
        let wrong_domain = other_domain.mint_pid(1, 0).expect("valid test pid");

        for owner in [external, wrong_domain] {
            let error = table
                .open_port(&cat_config(), owner, &handle)
                .expect_err("nonlocal owner must be rejected before spawn");
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
            assert!(table.is_empty(), "rejection must not allocate a port slot");
        }
    }

    #[test]
    fn rights_bearing_operations_reject_same_number_nonlocal_identities() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 1);
        let port = table
            .open_port(&cat_config(), owner.clone(), &handle)
            .expect("open local port");
        let local_ref = make_ref(&table, 7);
        table
            .add_port_monitor(
                &port,
                PortMonitor {
                    mref: local_ref.clone(),
                    observer: owner.clone(),
                    name: None,
                },
            )
            .expect("local monitor");

        let other_domain = VmIdentityDomain::new();
        let wrong_port = other_domain
            .mint_port(port.id())
            .expect("valid same-number port");
        let wrong_pid = other_domain
            .mint_pid(owner.id(), owner.serial())
            .expect("valid same-number pid");
        let ids = local_ref.ids();
        let wrong_ref = other_domain
            .mint_ref([ids[0], ids[1], ids[2]])
            .expect("valid same-number ref");
        let external_port = DreamPort::external(port.to_erly());
        let external_ref = DreamRef::external(local_ref.to_erly());

        assert_eq!(
            table.is_port_open(&wrong_port),
            Err(PortIdentityError::NonLocalPort)
        );
        assert_eq!(
            table.is_port_open(&external_port),
            Err(PortIdentityError::NonLocalPort)
        );
        assert_eq!(
            table.connect_port(&port, wrong_pid),
            Err(PortIdentityError::NonLocalPid)
        );
        assert_eq!(
            table.remove_port_monitor(&port, &wrong_ref),
            Err(PortIdentityError::NonLocalRef)
        );
        assert_eq!(
            table.remove_port_monitor(&port, &external_ref),
            Err(PortIdentityError::NonLocalRef)
        );
        assert_eq!(
            table
                .info_snapshot(&port)
                .expect("local port")
                .expect("port remains open")
                .owner,
            owner
        );
        assert_eq!(
            table.port_monitored_by(&port).expect("local port").len(),
            1,
            "rejected monitor removals must not mutate the monitor set"
        );

        let _ = table.close_port(&port);
    }

    /// `port_snapshot` captures the crash-dump fields for a real spawn port and
    /// an in-VM ram_file port, and omits the ownerless IP tracers.
    #[test]
    fn port_snapshot_captures_spawn_and_ram_file() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());

        let spawn_owner = make_pid(&table, 1);
        let spawn_id = table
            .open_port(&cat_config(), spawn_owner.clone(), &handle)
            .expect("open spawn port");

        let ram_owner = make_pid(&table, 2);
        let ram_id = table
            .register_ram_file(false, ram_owner.clone())
            .expect("local owner");

        let snap = table.port_snapshot();
        assert_eq!(snap.len(), 2, "both owned ports must be snapshotted");

        let spawn = snap
            .iter()
            .find(|s| s.id == spawn_id.to_string())
            .expect("spawn port in snapshot");
        assert_eq!(spawn.slot, spawn_id.id());
        assert_eq!(spawn.connected_pid, spawn_owner.to_string());
        assert_eq!(spawn.name, "/bin/cat", "spawn port name is the program");
        assert!(spawn.binary_mode, "cat_config opens in binary mode");
        // The byte counters are present (Some) even at zero: a live host-driven
        // port always tracks them.
        assert!(spawn.input_bytes.is_some(), "spawn port tracks Input");
        assert!(spawn.output_bytes.is_some(), "spawn port tracks Output");
        assert!(spawn.queue_bytes.is_some(), "spawn port tracks Queue");

        let ram = snap
            .iter()
            .find(|s| s.id == ram_id.to_string())
            .expect("ram_file port in snapshot");
        assert_eq!(ram.connected_pid, ram_owner.to_string());
        assert_eq!(ram.name, "ram_file_drv", "ram_file driver name");
        // A ram_file port keeps an in-memory buffer, not a host byte stream, so
        // it reports no Input/Output/Queue counters (honest absence).
        assert_eq!(ram.input_bytes, None);
        assert_eq!(ram.output_bytes, None);
        assert_eq!(ram.queue_bytes, None);

        let _ = table.close_port(&spawn_id);
    }

    #[test]
    fn close_ports_for_owner_removes_owned_ports() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner_a = make_pid(&table, 10);
        let owner_b = make_pid(&table, 99);
        let _p1 = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open 1");
        let _p2 = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open 2");
        let _p3 = table
            .open_port(&cat_config(), owner_b.clone(), &handle)
            .expect("open 3");

        assert_eq!(table.len(), 3);

        let closed = close_owned_fixture_ports(&mut table, &owner_a).expect("local owner");
        assert_eq!(closed.len(), 2, "owner_a has 2 ports");
        assert_eq!(table.len(), 1, "owner_b port remains");
    }

    #[test]
    fn echo_port_drains_data() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let port_id = table
            .open_port(&echo_config(), make_pid(&table, 1), &handle)
            .expect("open_port");

        // Give the reader task time to receive output.
        handle.block_on(async { tokio::time::sleep(std::time::Duration::from_millis(150)).await });

        let msgs = take_test_port_messages(&mut table);
        let data_msgs: Vec<_> = msgs
            .iter()
            .filter(|(id, _, _)| *id == port_id)
            .filter(|(_, _, m)| matches!(m, PortMessage::Data(_)))
            .collect();
        assert!(
            !data_msgs.is_empty(),
            "/bin/echo must deliver at least one Data message"
        );

        let _ = table.close_port(&port_id);
    }

    #[test]
    fn connect_port_changes_owner() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner_a = make_pid(&table, 1);
        let owner_b = make_pid(&table, 2);
        let port_id = table
            .open_port(&cat_config(), owner_a.clone(), &handle)
            .expect("open_port");

        assert!(
            table
                .connect_port(&port_id, owner_b.clone())
                .expect("local identities")
        );
        let port = table
            .get(&port_id)
            .expect("local port")
            .expect("port must exist");
        assert_eq!(
            port.owner_pid, owner_b,
            "owner must have changed to owner_b"
        );

        // Closing for owner_b should now find the port; owner_a should find none.
        let closed_a = close_owned_fixture_ports(&mut table, &owner_a).expect("local owner");
        assert!(closed_a.is_empty(), "owner_a no longer owns any ports");
    }

    #[test]
    fn port_ids_returns_all_open_port_ids() {
        // Local iteration remains available for the original table owner;
        // node-wide erlang:ports/0 uses the shared committed identity index.
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        assert_eq!(table.port_ids().count(), 0, "empty table must yield no IDs");

        let p1 = table
            .open_port(&cat_config(), make_pid(&table, 1), &handle)
            .expect("open port 1");
        let p2 = table
            .open_port(&cat_config(), make_pid(&table, 2), &handle)
            .expect("open port 2");

        let ids: Vec<_> = table.port_ids().collect();
        assert_eq!(ids.len(), 2, "two open ports must yield two IDs");
        assert!(ids.contains(&p1), "port_ids must include port 1 ID");
        assert!(ids.contains(&p2), "port_ids must include port 2 ID");

        let _ = table.close_port(&p1);
        assert_eq!(
            table.port_ids().count(),
            1,
            "after closing one port, one ID remains"
        );
    }

    // -----------------------------------------------------------------------
    // Busy-port suspend event recording for system_monitor (chunk 3)
    // -----------------------------------------------------------------------

    #[test]
    fn busy_port_command_records_suspend_event() {
        use std::sync::atomic::Ordering;
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 7);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open cat");

        // Force the port busy (simulate a full output queue from a prior sender).
        table
            .get_mut(&port_id)
            .expect("local port")
            .expect("port present")
            .busy
            .store(true, Ordering::Release);

        // A `port_command` on the busy port records the suspending sender so the
        // scheduler can emit `{monitor, SusPid, busy_port, Port}`.
        let sender = make_pid(&table, 8);
        dreamvm_resources::async_bif::set_current_pid(sender.clone());
        let write = {
            let _g = handle.enter();
            table.write(&port_id, b"x")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        // The monitor record and the sender's suspend answer come from the SAME
        // busy read: the write reports it, and the table records from that
        // report rather than from a second `port.is_busy()` of its own.
        assert!(
            write.expect("busy write must not fail").suspended,
            "a write to a busy port must report OTP's ERTS_PORT_OP_BUSY"
        );
        assert_eq!(
            take_test_busy_suspends(&mut table),
            vec![(sender, port_id)],
            "a busy port_command must record (SusPid, Port)"
        );
        // The drain is one-shot.
        assert!(
            take_test_busy_suspends(&mut table).is_empty(),
            "take_busy_suspends must clear the queue"
        );
    }

    #[test]
    fn non_busy_port_command_records_no_suspend_event() {
        let handle = local_handle();
        let mut table = PortTable::new(VmIdentityDomain::new());
        let owner = make_pid(&table, 9);
        let port_id = table
            .open_port(&cat_config(), owner, &handle)
            .expect("open cat");

        let sender = make_pid(&table, 10);
        dreamvm_resources::async_bif::set_current_pid(sender);
        let write = {
            let _g = handle.enter();
            table.write(&port_id, b"x")
        };
        dreamvm_resources::async_bif::clear_current_pid();

        assert!(
            !write.expect("write must not fail").suspended,
            "a write to a non-busy port must report OTP's ERTS_PORT_OP_DONE"
        );
        assert!(
            take_test_busy_suspends(&mut table).is_empty(),
            "a non-busy port_command must not record a suspend event"
        );
    }
}

#[cfg(test)]
#[path = "table_accept_zero_gate_tests.rs"]
mod accept_zero_gate_tests;
