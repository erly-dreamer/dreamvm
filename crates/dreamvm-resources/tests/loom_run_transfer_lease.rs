//! Bounded Loom proof for the selected RA-3/RA-4 run-transfer lease seam.
//!
//! The production scheduler remains unchanged. This model keeps the RA-3
//! demand cell, resident execution state, and exact owner of one boxed resident
//! independent. This file's local queue models the cross-scheduler channel:
//! it holds a move-only envelope between publication and drain, so the proof
//! covers envelope custody, not the real transport's delivery guarantees.
//! Guard, envelope, installer, and recovery paths each retain exactly one
//! owner and never implement `Clone`.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_run_transfer_lease
//! ```

#![cfg(loom)]

use core::marker::PhantomData;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use loom::sync::atomic::AtomicUsize;
use loom::sync::{Arc, Mutex};

struct Channel<T>(std::marker::PhantomData<T>);
struct Sender<T>(Arc<Mutex<Vec<T>>>);
struct Receiver<T>(Arc<Mutex<Vec<T>>>);

impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<T> Channel<T> {
    fn new() -> (Sender<T>, Receiver<T>) {
        let q = Arc::new(Mutex::new(Vec::new()));
        (Sender(Arc::clone(&q)), Receiver(q))
    }
}

impl<T> Sender<T> {
    fn send(&self, value: T) {
        self.0.lock().unwrap().push(value);
    }
}

impl<T> Receiver<T> {
    fn drain(&self) -> Vec<T> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

const VM_DOMAIN: usize = 3;
const PID_ID: usize = 17;
const PID_SERIAL: usize = 4;
const DIRECTORY_GENERATION: usize = 9;
const INITIAL_ROUTE_GENERATION: usize = 12;
const INITIAL_DEMAND_GENERATION: usize = 21;
const GRANT_GENERATION: usize = 7;
const SOURCE: usize = 1;
const DESTINATION: usize = 2;
const RECOVERY: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum GrantPhase {
    Idle,
    Demand,
    Offered,
    Accepted,
    InFlight,
    ClosingInFlight,
    Closed,
    Exhausted,
    Failed,
}

impl GrantPhase {
    fn decode(value: usize) -> Self {
        match value {
            0 => Self::Idle,
            1 => Self::Demand,
            2 => Self::Offered,
            3 => Self::Accepted,
            4 => Self::InFlight,
            5 => Self::ClosingInFlight,
            6 => Self::Closed,
            7 => Self::Exhausted,
            8 => Self::Failed,
            _ => panic!("unknown grant phase {value}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResidentPhase {
    SeatedIdle,
    Running,
    Reserved,
    InFlight,
    Installing,
    SeatedDestination,
    Recovering,
    ClosingProcess,
    Dead,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Location {
    SourceSlot,
    SourceGuard,
    OutboundEnvelope,
    Channel,
    Installer,
    DestinationSlot,
    RecoverySchedulerSlot,
    RecoveryQueue,
    TerminalCleanup,
    Dropped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResidentIdentity {
    vm_domain: usize,
    pid_id: usize,
    pid_serial: usize,
    directory_generation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GrantCapability {
    resident: ResidentIdentity,
    source: usize,
    destination: usize,
    route_generation: usize,
    demand_generation: usize,
    grant_generation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TransferCapability {
    grant: GrantCapability,
    flight_route_generation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Quiescence {
    roots_published: bool,
    effect_resumable: bool,
    native_activation: bool,
    gc_borrow: bool,
    record_borrows: usize,
}

impl Quiescence {
    const READY: Self = Self {
        roots_published: true,
        effect_resumable: true,
        native_activation: false,
        gc_borrow: false,
        record_borrows: 0,
    };

    fn permits_transfer(self) -> bool {
        self.roots_published
            && self.effect_resumable
            && !self.native_activation
            && !self.gc_borrow
            && self.record_borrows == 0
    }
}

struct RecordOwner {
    body: Box<u8>,
    drops: Arc<AtomicUsize>,
}

impl RecordOwner {
    fn new(drops: Arc<AtomicUsize>) -> Self {
        Self {
            body: Box::new(29),
            drops,
        }
    }
}

impl Drop for RecordOwner {
    fn drop(&mut self) {
        assert_eq!(*self.body, 29);
        assert_eq!(
            self.drops.fetch_add(1, Ordering::Relaxed),
            0,
            "the one resident box may be dropped only once"
        );
    }
}

struct Ledger {
    identity: ResidentIdentity,
    demand_generation: usize,
    route_generation: usize,
    owner: usize,
    resident_phase: ResidentPhase,
    location: Location,
    source: Option<RecordOwner>,
    destination: Option<RecordOwner>,
    recovery: Option<RecoveryPayload>,
    terminal: Option<RecordOwner>,
    source_online: bool,
    destination_online: bool,
    recovery_online: bool,
    process_open: bool,
    vm_live: bool,
    run_active: bool,
    process_close_pending: bool,
    ingress_published: usize,
    ingress_observed: usize,
    runnable_publications: usize,
}

impl Ledger {
    fn owner_count(&self) -> usize {
        usize::from(self.source.is_some())
            + usize::from(self.destination.is_some())
            + usize::from(self.recovery.is_some())
            + usize::from(self.terminal.is_some())
            + usize::from(matches!(
                self.location,
                Location::SourceGuard
                    | Location::OutboundEnvelope
                    | Location::Channel
                    | Location::Installer
            ))
    }

    fn matches(&self, capability: GrantCapability) -> bool {
        capability.resident == self.identity
            && capability.source == SOURCE
            && capability.destination == DESTINATION
            && capability.route_generation == self.route_generation
            && capability.demand_generation == self.demand_generation
            && capability.grant_generation == GRANT_GENERATION
    }
}

struct Protocol {
    phase: AtomicUsize,
    ledger: Mutex<Ledger>,
    notifications: AtomicUsize,
    drops: Arc<AtomicUsize>,
}

impl Protocol {
    fn new(route_generation: usize, demand_generation: usize) -> Arc<Self> {
        let drops = Arc::new(AtomicUsize::new(0));
        Arc::new(Self {
            phase: AtomicUsize::new(GrantPhase::Idle as usize),
            ledger: Mutex::new(Ledger {
                identity: ResidentIdentity {
                    vm_domain: VM_DOMAIN,
                    pid_id: PID_ID,
                    pid_serial: PID_SERIAL,
                    directory_generation: DIRECTORY_GENERATION,
                },
                demand_generation,
                route_generation,
                owner: SOURCE,
                resident_phase: ResidentPhase::SeatedIdle,
                location: Location::SourceSlot,
                source: Some(RecordOwner::new(Arc::clone(&drops))),
                destination: None,
                recovery: None,
                terminal: None,
                source_online: true,
                destination_online: true,
                recovery_online: true,
                process_open: true,
                vm_live: true,
                run_active: false,
                process_close_pending: false,
                ingress_published: 5,
                ingress_observed: 3,
                runnable_publications: 0,
            }),
            notifications: AtomicUsize::new(0),
            drops,
        })
    }

    fn phase(&self) -> GrantPhase {
        GrantPhase::decode(self.phase.load(Ordering::Acquire))
    }

    fn set_phase(&self, phase: GrantPhase) {
        self.phase.store(phase as usize, Ordering::Release);
    }

    fn offer_and_accept(&self) -> GrantCapability {
        assert!(
            self.phase
                .compare_exchange(
                    GrantPhase::Idle as usize,
                    GrantPhase::Demand as usize,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        );
        assert!(
            self.phase
                .compare_exchange(
                    GrantPhase::Demand as usize,
                    GrantPhase::Offered as usize,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        );
        self.notifications.fetch_add(1, Ordering::Relaxed);
        assert!(
            self.phase
                .compare_exchange(
                    GrantPhase::Offered as usize,
                    GrantPhase::Accepted as usize,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
        );
        self.notifications.fetch_add(1, Ordering::Relaxed);
        let ledger = self.ledger.lock().expect("resident ledger lock");
        GrantCapability {
            resident: ledger.identity,
            source: SOURCE,
            destination: DESTINATION,
            route_generation: ledger.route_generation,
            demand_generation: ledger.demand_generation,
            grant_generation: GRANT_GENERATION,
        }
    }

    fn advance_grant(&self, ledger: &mut Ledger) {
        if ledger.demand_generation == usize::MAX {
            self.set_phase(GrantPhase::Exhausted);
        } else {
            ledger.demand_generation += 1;
            self.set_phase(GrantPhase::Idle);
        }
    }

    fn cancel_accepted(&self) -> bool {
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        if self.phase() != GrantPhase::Accepted
            || ledger.location != Location::SourceSlot
            || ledger.run_active
        {
            return false;
        }
        self.advance_grant(&mut ledger);
        true
    }

    fn acquire_run(protocol: &Arc<Self>) -> Option<RuntimeRunLease> {
        let mut ledger = protocol.ledger.lock().expect("resident ledger lock");
        if !matches!(
            protocol.phase(),
            GrantPhase::Idle | GrantPhase::Exhausted | GrantPhase::Failed
        ) || !matches!(
            ledger.resident_phase,
            ResidentPhase::SeatedIdle | ResidentPhase::SeatedDestination
        ) || ledger.run_active
            || (!ledger.source_online && ledger.owner == SOURCE)
        {
            return None;
        }
        ledger.run_active = true;
        ledger.resident_phase = ResidentPhase::Running;
        Some(RuntimeRunLease {
            protocol: Arc::clone(protocol),
            _scheduler_thread: PhantomData,
        })
    }

    fn reserve(
        protocol: &Arc<Self>,
        capability: GrantCapability,
        quiescence: Quiescence,
    ) -> Option<SourceGuard> {
        let mut ledger = protocol.ledger.lock().expect("resident ledger lock");
        if protocol.phase() != GrantPhase::Accepted
            || ledger.location != Location::SourceSlot
            || ledger.run_active
            || !quiescence.permits_transfer()
            || !ledger.matches(capability)
        {
            return None;
        }
        if ledger.route_generation == usize::MAX {
            protocol.set_phase(GrantPhase::Exhausted);
            return None;
        }
        let resident = ledger.source.take().expect("source owns resident");
        ledger.resident_phase = ResidentPhase::Reserved;
        ledger.location = Location::SourceGuard;
        Some(SourceGuard {
            protocol: Arc::clone(protocol),
            resident: Some(resident),
            capability,
            flight_route_generation: None,
            protocol_failed: false,
        })
    }

    fn close_source_endpoint(&self) {
        self.ledger
            .lock()
            .expect("resident ledger lock")
            .source_online = false;
    }

    fn close_destination_endpoint(&self) {
        self.ledger
            .lock()
            .expect("resident ledger lock")
            .destination_online = false;
    }

    fn close_both_endpoints(&self) {
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        ledger.source_online = false;
        ledger.destination_online = false;
    }

    fn close_process(&self, vm_teardown: bool) {
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        ledger.process_open = false;
        ledger.process_close_pending = true;
        if vm_teardown {
            ledger.vm_live = false;
            ledger.source_online = false;
            ledger.destination_online = false;
            ledger.recovery_online = false;
        }
        self.set_phase(GrantPhase::ClosingInFlight);
        ledger.resident_phase = ResidentPhase::ClosingProcess;
        if !ledger.run_active {
            let resident = ledger.source.take().or_else(|| ledger.destination.take());
            if let Some(resident) = resident {
                assert!(ledger.terminal.replace(resident).is_none());
                ledger.location = Location::TerminalCleanup;
            }
        }
    }

    fn deposit_recovery(&self, payload: RecoveryPayload) {
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        if ledger.vm_live && ledger.process_open {
            assert!(ledger.recovery.replace(payload).is_none());
            ledger.resident_phase = ResidentPhase::Recovering;
            ledger.location = Location::RecoveryQueue;
        } else {
            assert!(ledger.terminal.replace(payload.resident).is_none());
            ledger.resident_phase = ResidentPhase::ClosingProcess;
            ledger.location = Location::TerminalCleanup;
        }
    }

    fn reconcile_recovery(&self) -> bool {
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        let Some(payload) = ledger.recovery.take() else {
            return false;
        };
        assert_eq!(payload.identity, ledger.identity);
        let home = if ledger.source_online {
            SOURCE
        } else if ledger.destination_online {
            DESTINATION
        } else {
            assert!(ledger.recovery_online);
            RECOVERY
        };
        let route_generation = payload
            .flight_route_generation
            .unwrap_or(ledger.route_generation);
        ledger.ingress_observed = ledger.ingress_published;
        ledger.route_generation = route_generation;
        ledger.owner = home;
        ledger.resident_phase = if home == SOURCE {
            ResidentPhase::SeatedIdle
        } else {
            ResidentPhase::SeatedDestination
        };
        ledger.location = match home {
            SOURCE => Location::SourceSlot,
            DESTINATION => Location::DestinationSlot,
            RECOVERY => Location::RecoverySchedulerSlot,
            _ => unreachable!(),
        };
        match home {
            SOURCE => assert!(ledger.source.replace(payload.resident).is_none()),
            DESTINATION | RECOVERY => {
                assert!(ledger.destination.replace(payload.resident).is_none())
            }
            _ => unreachable!(),
        }
        ledger.runnable_publications += 1;
        if payload.protocol_failed {
            self.set_phase(GrantPhase::Failed);
        } else {
            self.advance_grant(&mut ledger);
        }
        true
    }

    fn cleanup_terminal(&self) {
        let resident = {
            let mut ledger = self.ledger.lock().expect("resident ledger lock");
            ledger.ingress_observed = ledger.ingress_published;
            ledger
                .terminal
                .take()
                .expect("terminal owner holds resident")
        };
        drop(resident);
        let mut ledger = self.ledger.lock().expect("resident ledger lock");
        ledger.resident_phase = ResidentPhase::Dead;
        ledger.location = Location::Dropped;
        self.set_phase(GrantPhase::Closed);
    }

    fn assert_live_conservation(&self) {
        let ledger = self.ledger.lock().expect("resident ledger lock");
        assert_eq!(ledger.owner_count(), 1);
        assert_eq!(self.drops.load(Ordering::Acquire), 0);
        if ledger.runnable_publications > 0 {
            assert_eq!(ledger.ingress_observed, ledger.ingress_published);
        }
    }

    fn assert_terminal_conservation(&self) {
        let ledger = self.ledger.lock().expect("resident ledger lock");
        assert_eq!(ledger.owner_count(), 0);
        assert_eq!(ledger.resident_phase, ResidentPhase::Dead);
        assert_eq!(ledger.location, Location::Dropped);
        assert_eq!(self.drops.load(Ordering::Acquire), 1);
        assert_eq!(self.phase(), GrantPhase::Closed);
    }
}

struct RuntimeRunLease {
    protocol: Arc<Protocol>,
    _scheduler_thread: PhantomData<Rc<()>>,
}

impl Drop for RuntimeRunLease {
    fn drop(&mut self) {
        let mut ledger = self.protocol.ledger.lock().expect("resident ledger lock");
        assert!(ledger.run_active);
        ledger.run_active = false;
        if ledger.process_close_pending {
            let resident = ledger.source.take().or_else(|| ledger.destination.take());
            let resident = resident.expect("running slot owns resident");
            assert!(ledger.terminal.replace(resident).is_none());
            ledger.resident_phase = ResidentPhase::ClosingProcess;
            ledger.location = Location::TerminalCleanup;
            self.protocol.set_phase(GrantPhase::ClosingInFlight);
        } else {
            ledger.resident_phase = if ledger.owner == SOURCE {
                ResidentPhase::SeatedIdle
            } else {
                ResidentPhase::SeatedDestination
            };
        }
    }
}

struct SourceGuard {
    protocol: Arc<Protocol>,
    resident: Option<RecordOwner>,
    capability: GrantCapability,
    flight_route_generation: Option<usize>,
    protocol_failed: bool,
}

impl SourceGuard {
    fn publish_in_flight(&mut self) -> bool {
        let mut ledger = self.protocol.ledger.lock().expect("resident ledger lock");
        if !ledger.matches(self.capability) {
            return false;
        }
        if self
            .protocol
            .phase
            .compare_exchange(
                GrantPhase::Accepted as usize,
                GrantPhase::InFlight as usize,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        let next = ledger
            .route_generation
            .checked_add(1)
            .expect("reserve terminalizes route exhaustion");
        ledger.route_generation = next;
        ledger.resident_phase = ResidentPhase::InFlight;
        self.flight_route_generation = Some(next);
        true
    }

    fn into_envelope(mut self) -> TransferEnvelope {
        let flight_route_generation = self
            .flight_route_generation
            .expect("InFlight must precede envelope construction");
        let resident = self.resident.take().expect("guard owns resident");
        self.protocol
            .ledger
            .lock()
            .expect("resident ledger lock")
            .location = Location::OutboundEnvelope;
        TransferEnvelope {
            protocol: Arc::clone(&self.protocol),
            resident: Some(resident),
            capability: TransferCapability {
                grant: self.capability,
                flight_route_generation,
            },
            protocol_failed: self.protocol_failed,
        }
    }
}

impl Drop for SourceGuard {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.protocol.deposit_recovery(RecoveryPayload {
                resident,
                identity: self.capability.resident,
                flight_route_generation: self.flight_route_generation,
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

struct RecoveryPayload {
    resident: RecordOwner,
    identity: ResidentIdentity,
    flight_route_generation: Option<usize>,
    protocol_failed: bool,
}

struct TransferEnvelope {
    protocol: Arc<Protocol>,
    resident: Option<RecordOwner>,
    capability: TransferCapability,
    protocol_failed: bool,
}

impl TransferEnvelope {
    fn mark_channel(&self) {
        self.protocol
            .ledger
            .lock()
            .expect("resident ledger lock")
            .location = Location::Channel;
    }

    fn into_installer(mut self) -> Installer {
        let resident = self.resident.take().expect("envelope owns resident");
        let mut ledger = self.protocol.ledger.lock().expect("resident ledger lock");
        ledger.resident_phase = ResidentPhase::Installing;
        ledger.location = Location::Installer;
        drop(ledger);
        Installer {
            protocol: Arc::clone(&self.protocol),
            resident: Some(resident),
            capability: self.capability,
            protocol_failed: self.protocol_failed,
        }
    }
}

impl Drop for TransferEnvelope {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.protocol.deposit_recovery(RecoveryPayload {
                resident,
                identity: self.capability.grant.resident,
                flight_route_generation: Some(self.capability.flight_route_generation),
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

struct Installer {
    protocol: Arc<Protocol>,
    resident: Option<RecordOwner>,
    capability: TransferCapability,
    protocol_failed: bool,
}

impl Installer {
    fn install(mut self) -> bool {
        let mut ledger = self.protocol.ledger.lock().expect("resident ledger lock");
        if self.protocol.phase() != GrantPhase::InFlight
            || !ledger.vm_live
            || !ledger.process_open
            || !ledger.destination_online
            || self.capability.grant.resident != ledger.identity
            || self.capability.flight_route_generation != ledger.route_generation
        {
            return false;
        }
        ledger.ingress_observed = ledger.ingress_published;
        let resident = self.resident.take().expect("installer owns resident");
        assert!(ledger.destination.replace(resident).is_none());
        ledger.owner = DESTINATION;
        ledger.resident_phase = ResidentPhase::SeatedDestination;
        ledger.location = Location::DestinationSlot;
        ledger.runnable_publications += 1;
        self.protocol.advance_grant(&mut ledger);
        true
    }

    fn reject_for_recovery(mut self, protocol_failed: bool) {
        self.protocol_failed = protocol_failed;
    }
}

impl Drop for Installer {
    fn drop(&mut self) {
        if let Some(resident) = self.resident.take() {
            self.protocol.deposit_recovery(RecoveryPayload {
                resident,
                identity: self.capability.grant.resident,
                flight_route_generation: Some(self.capability.flight_route_generation),
                protocol_failed: self.protocol_failed,
            });
        }
    }
}

fn channel() -> (Sender<TransferEnvelope>, Receiver<TransferEnvelope>) {
    Channel::new()
}

fn bounded_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.max_branches = 260;
    builder.preemption_bound = Some(3);
    builder.check(f);
}

#[test]
fn run_lease_and_every_ra6_borrow_exclude_extraction() {
    bounded_model(|| {
        let running = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let lease = Protocol::acquire_run(&running).expect("seated process runs");
        let capability = running.offer_and_accept();
        assert!(Protocol::reserve(&running, capability, Quiescence::READY).is_none());
        running.close_process(false);
        {
            let ledger = running.ledger.lock().expect("resident ledger lock");
            assert!(ledger.run_active);
            assert!(ledger.terminal.is_none());
        }
        drop(lease);
        running.cleanup_terminal();
        running.assert_terminal_conservation();

        for busy in [
            Quiescence {
                roots_published: false,
                ..Quiescence::READY
            },
            Quiescence {
                effect_resumable: false,
                ..Quiescence::READY
            },
            Quiescence {
                native_activation: true,
                ..Quiescence::READY
            },
            Quiescence {
                gc_borrow: true,
                ..Quiescence::READY
            },
            Quiescence {
                record_borrows: 1,
                ..Quiescence::READY
            },
        ] {
            let blocked = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
            let capability = blocked.offer_and_accept();
            assert!(Protocol::reserve(&blocked, capability, busy).is_none());
            assert!(blocked.cancel_accepted());
            blocked.assert_live_conservation();
        }
    });
}

#[test]
fn accepted_destination_close_cancels_before_extraction() {
    bounded_model(|| {
        let protocol = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let capability = protocol.offer_and_accept();
        protocol.close_destination_endpoint();
        assert!(protocol.cancel_accepted());
        assert!(Protocol::reserve(&protocol, capability, Quiescence::READY).is_none());
        protocol.assert_live_conservation();
        assert!(Protocol::acquire_run(&protocol).is_some());
    });
}

#[test]
fn in_flight_can_precede_send_and_source_endpoint_close_still_installs() {
    bounded_model(|| {
        let protocol = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let capability = protocol.offer_and_accept();
        let mut guard =
            Protocol::reserve(&protocol, capability, Quiescence::READY).expect("source guard");
        assert!(guard.publish_in_flight());
        let envelope = guard.into_envelope();
        let (sender, receiver) = channel();

        protocol.notifications.fetch_add(2, Ordering::Relaxed);
        assert_eq!(protocol.phase(), GrantPhase::InFlight);
        assert!(receiver.drain().is_empty());
        assert_eq!(
            protocol
                .ledger
                .lock()
                .expect("resident ledger lock")
                .location,
            Location::OutboundEnvelope
        );

        protocol.close_source_endpoint();
        envelope.mark_channel();
        sender.send(envelope);
        let installer = receiver
            .drain()
            .pop()
            .expect("channel owns one envelope")
            .into_installer();
        assert!(installer.install());
        let ledger = protocol.ledger.lock().expect("resident ledger lock");
        assert_eq!(ledger.location, Location::DestinationSlot);
        assert_eq!(ledger.runnable_publications, 1);
        assert_eq!(ledger.ingress_observed, ledger.ingress_published);
        drop(ledger);
        protocol.assert_live_conservation();
    });
}

#[test]
fn destination_and_simultaneous_endpoint_close_recover_without_process_loss() {
    for both in [false, true] {
        bounded_model(move || {
            let protocol = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
            let capability = protocol.offer_and_accept();
            let mut guard =
                Protocol::reserve(&protocol, capability, Quiescence::READY).expect("source guard");
            assert!(guard.publish_in_flight());
            let envelope = guard.into_envelope();
            let (sender, receiver) = channel();
            envelope.mark_channel();
            sender.send(envelope);
            if both {
                protocol.close_both_endpoints();
            } else {
                protocol.close_destination_endpoint();
            }
            let installer = receiver
                .drain()
                .pop()
                .expect("one envelope")
                .into_installer();
            assert!(!installer.install());
            assert!(protocol.reconcile_recovery());
            let ledger = protocol.ledger.lock().expect("resident ledger lock");
            assert_eq!(
                ledger.location,
                if both {
                    Location::RecoverySchedulerSlot
                } else {
                    Location::SourceSlot
                }
            );
            assert_eq!(ledger.runnable_publications, 1);
            assert_eq!(ledger.ingress_observed, ledger.ingress_published);
            drop(ledger);
            protocol.assert_live_conservation();
        });
    }
}

#[test]
fn unwind_channel_teardown_install_failure_and_protocol_failure_recover_once() {
    bounded_model(|| {
        let unwind = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let capability = unwind.offer_and_accept();
        let mut guard =
            Protocol::reserve(&unwind, capability, Quiescence::READY).expect("source guard");
        assert!(guard.publish_in_flight());
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _armed_guard = guard;
            panic!("injected unwind after InFlight publication");
        }));
        assert!(result.is_err());
        assert!(unwind.reconcile_recovery());
        unwind.assert_live_conservation();

        let dropped = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let capability = dropped.offer_and_accept();
        let mut guard =
            Protocol::reserve(&dropped, capability, Quiescence::READY).expect("source guard");
        assert!(guard.publish_in_flight());
        let envelope = guard.into_envelope();
        let (sender, receiver) = channel();
        envelope.mark_channel();
        sender.send(envelope);
        drop(sender);
        drop(receiver);
        assert!(dropped.reconcile_recovery());
        dropped.assert_live_conservation();

        for protocol_failed in [false, true] {
            let failed = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
            let capability = failed.offer_and_accept();
            let mut guard =
                Protocol::reserve(&failed, capability, Quiescence::READY).expect("source guard");
            assert!(guard.publish_in_flight());
            let installer = guard.into_envelope().into_installer();
            installer.reject_for_recovery(protocol_failed);
            assert!(failed.reconcile_recovery());
            assert_eq!(
                failed.phase(),
                if protocol_failed {
                    GrantPhase::Failed
                } else {
                    GrantPhase::Idle
                }
            );
            failed.assert_live_conservation();
            if protocol_failed {
                assert!(Protocol::acquire_run(&failed).is_some());
            }
        }
    });
}

#[test]
fn process_close_and_vm_teardown_races_never_resurrect_or_double_drop() {
    for teardown in [false, true] {
        bounded_model(move || {
            let protocol = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
            let capability = protocol.offer_and_accept();
            let (sender, receiver) = channel();

            let transfer_protocol = Arc::clone(&protocol);
            let transfer = loom::thread::spawn(move || {
                let Some(mut guard) =
                    Protocol::reserve(&transfer_protocol, capability, Quiescence::READY)
                else {
                    return;
                };
                if !guard.publish_in_flight() {
                    return;
                }
                let envelope = guard.into_envelope();
                envelope.mark_channel();
                sender.send(envelope);
            });

            let close_protocol = Arc::clone(&protocol);
            let close = loom::thread::spawn(move || close_protocol.close_process(teardown));

            transfer.join().expect("transfer thread panicked");
            close.join().expect("close thread panicked");
            drop(receiver);

            protocol.cleanup_terminal();
            protocol.assert_terminal_conservation();
            assert!(!matches!(
                protocol.phase(),
                GrantPhase::Idle | GrantPhase::InFlight
            ));
        });
    }
}

#[test]
fn stamped_capabilities_and_generation_terminal_states_never_reuse_authority() {
    bounded_model(|| {
        let stale = Protocol::new(INITIAL_ROUTE_GENERATION, INITIAL_DEMAND_GENERATION);
        let mut capability = stale.offer_and_accept();
        capability.resident.vm_domain += 1;
        assert!(Protocol::reserve(&stale, capability, Quiescence::READY).is_none());
        assert!(stale.cancel_accepted());
        stale.assert_live_conservation();

        let demand = Protocol::new(INITIAL_ROUTE_GENERATION, usize::MAX);
        let _capability = demand.offer_and_accept();
        assert!(demand.cancel_accepted());
        assert_eq!(demand.phase(), GrantPhase::Exhausted);
        demand.assert_live_conservation();
        assert!(Protocol::acquire_run(&demand).is_some());

        let route = Protocol::new(usize::MAX, INITIAL_DEMAND_GENERATION);
        let capability = route.offer_and_accept();
        assert!(Protocol::reserve(&route, capability, Quiescence::READY).is_none());
        assert_eq!(route.phase(), GrantPhase::Exhausted);
        route.assert_live_conservation();
        assert!(Protocol::acquire_run(&route).is_some());
    });
}
