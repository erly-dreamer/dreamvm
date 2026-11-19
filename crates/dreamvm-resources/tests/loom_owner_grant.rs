//! Bounded Loom proof for the selected RA-3 owner-granted shadow protocol.
//!
//! The production scheduler is intentionally unchanged. This model drives the
//! real packed `owner_grant::DemandCell` together with the existing loom-backed
//! cross-scheduler channel used for whole-record handoff. A notification is
//! counted, but never read as authority. The demand cell phase and exact
//! generation decide every transition.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_owner_grant
//! ```

#![cfg(loom)]

use std::sync::atomic::Ordering;

use dreamvm_resources::owner_grant::{
    DEMAND_MAX_GENERATION, DemandAdvance, DemandCell, DemandPhase, DemandPublish, DemandTable,
    DemandTicket,
};
use loom::sync::atomic::{AtomicBool, AtomicUsize};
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

const SCHEDULERS: usize = 3;
const SOURCE_A: usize = 1;
const SOURCE_B: usize = 2;
const RECORD: u8 = 17;

fn cell_at(generation: u64) -> Arc<DemandCell> {
    Arc::new(
        DemandTable::for_proof(SCHEDULERS, generation)
            .expect("loom topology is valid")
            .expect("multi-scheduler topology installs cells")
            .into_cells()
            .into_vec()
            .pop()
            .expect("installed table has a cell"),
    )
}

fn cell() -> Arc<DemandCell> {
    cell_at(0)
}

fn published(cell: &DemandCell) -> DemandTicket {
    match cell.publish() {
        DemandPublish::Published(ticket) => ticket,
        other => panic!("first publication must open demand: {other:?}"),
    }
}

fn cancel_before_flight(cell: &DemandCell, ticket: DemandTicket) -> bool {
    cell.cancel_open(ticket) != DemandAdvance::Lost
}

fn close_destination(cell: &DemandCell, locations: &Mutex<RecordLocations>) {
    let mut locations = locations.lock().expect("record locations lock");
    cell.close_permanently();
    if let Some(record) = locations.destination.take() {
        assert!(locations.terminal.replace(record).is_none());
    }
}

#[derive(Debug, Default)]
struct RecordLocations {
    source: Option<u8>,
    destination: Option<u8>,
    terminal: Option<u8>,
}

impl RecordLocations {
    fn with_source() -> Self {
        Self {
            source: Some(RECORD),
            destination: None,
            terminal: None,
        }
    }

    fn count(&self) -> usize {
        usize::from(self.source.is_some())
            + usize::from(self.destination.is_some())
            + usize::from(self.terminal.is_some())
    }
}

#[derive(Debug)]
struct Grant {
    ticket: DemandTicket,
    source: usize,
    record: Option<u8>,
}

struct GrantTransport {
    sender: Sender<Grant>,
    receiver: Receiver<Grant>,
    in_transit: Arc<AtomicUsize>,
    notifications: Arc<AtomicUsize>,
    stale: Arc<AtomicUsize>,
}

impl GrantTransport {
    fn new() -> Self {
        let (sender, receiver) = Channel::new();
        Self {
            sender,
            receiver,
            in_transit: Arc::new(AtomicUsize::new(0)),
            notifications: Arc::new(AtomicUsize::new(0)),
            stale: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn drain(&self, cell: &DemandCell, locations: &Mutex<RecordLocations>) {
        for grant in self.receiver.drain() {
            let Some(record) = grant.record else {
                let state = cell.snapshot();
                if state.generation() != grant.ticket.generation()
                    || !matches!(
                        state.phase(),
                        DemandPhase::InFlight | DemandPhase::ClosingInFlight
                    )
                    || state.source() != Some(grant.source)
                {
                    self.stale.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            };

            let mut locations = locations.lock().expect("record locations lock");
            loop {
                let state = cell.snapshot();
                if state.generation() != grant.ticket.generation()
                    || state.source() != Some(grant.source)
                {
                    assert!(locations.source.replace(record).is_none());
                    self.stale.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                match state.phase() {
                    DemandPhase::InFlight => {
                        if cell.complete_flight(grant.source, grant.ticket) != DemandAdvance::Lost {
                            assert!(locations.destination.replace(record).is_none());
                            break;
                        }
                    }
                    DemandPhase::ClosingInFlight => {
                        if cell.complete_closing_terminal(grant.source, grant.ticket) {
                            assert!(locations.terminal.replace(record).is_none());
                            break;
                        }
                    }
                    _ => {
                        assert!(locations.source.replace(record).is_none());
                        self.stale.fetch_add(1, Ordering::Relaxed);
                        break;
                    }
                }
            }
            self.in_transit.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

fn commit_grant(
    cell: &DemandCell,
    source: usize,
    ticket: DemandTicket,
    eligible: &AtomicBool,
    source_closed: &AtomicBool,
    locations: &Mutex<RecordLocations>,
    transport: &GrantTransport,
) -> bool {
    let mut locations = locations.lock().expect("record locations lock");
    if source_closed.load(Ordering::Acquire) || !eligible.load(Ordering::Acquire) {
        cell.cancel_accepted(source, ticket);
        return false;
    }
    if !cell.begin_flight(source, ticket) {
        return false;
    }
    let record = locations
        .source
        .take()
        .expect("source owns selected record");
    transport.in_transit.fetch_add(1, Ordering::AcqRel);
    drop(locations);
    transport.sender.send(Grant {
        ticket,
        source,
        record: Some(record),
    });
    transport.notifications.fetch_add(1, Ordering::Relaxed);
    true
}

fn close_source(
    cell: &DemandCell,
    source: usize,
    ticket: DemandTicket,
    source_closed: &AtomicBool,
    locations: &Mutex<RecordLocations>,
) {
    source_closed.store(true, Ordering::Release);
    let mut locations = locations.lock().expect("record locations lock");
    cell.cancel_accepted(source, ticket);
    if let Some(record) = locations.source.take() {
        assert!(locations.terminal.replace(record).is_none());
    }
}

fn bounded_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.max_branches = 200;
    builder.preemption_bound = Some(3);
    builder.check(f);
}

#[test]
fn producer_stage_and_drain_before_park_leave_no_unnotified_work() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);
        assert_eq!(cell.publish(), DemandPublish::Coalesced(ticket));

        let published = Arc::new(AtomicUsize::new(0));
        let parked = Arc::new(AtomicBool::new(false));
        let notified = Arc::new(AtomicUsize::new(0));
        let handled = Arc::new(AtomicBool::new(false));

        let producer_published = Arc::clone(&published);
        let producer_parked = Arc::clone(&parked);
        let producer_notified = Arc::clone(&notified);
        let producer_cell = Arc::clone(&cell);
        let producer = loom::thread::spawn(move || {
            producer_published.fetch_add(1, Ordering::Release);
            let phase = producer_cell.snapshot().phase();
            if producer_parked.load(Ordering::Acquire)
                || matches!(
                    phase,
                    DemandPhase::Demand
                        | DemandPhase::Offered
                        | DemandPhase::Accepted
                        | DemandPhase::InFlight
                )
            {
                producer_notified.fetch_add(1, Ordering::Relaxed);
            }
        });

        parked.store(true, Ordering::Release);
        if published.load(Ordering::Acquire) > 0 {
            assert!(cancel_before_flight(&cell, ticket));
            handled.store(true, Ordering::Release);
            parked.store(false, Ordering::Release);
        }

        producer.join().expect("producer panicked");
        if !handled.load(Ordering::Acquire) && published.load(Ordering::Acquire) > 0 {
            assert!(notified.load(Ordering::Acquire) > 0);
            cancel_before_flight(&cell, ticket);
            handled.store(true, Ordering::Release);
            parked.store(false, Ordering::Release);
        }

        assert!(handled.load(Ordering::Acquire));
        assert_eq!(published.load(Ordering::Acquire), 1);
    });
}

#[test]
fn competing_owners_cannot_both_offer_one_demand() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);

        let left_cell = Arc::clone(&cell);
        let right_cell = Arc::clone(&cell);
        let left = loom::thread::spawn(move || left_cell.offer(SOURCE_A, ticket));
        let right = loom::thread::spawn(move || right_cell.offer(SOURCE_B, ticket));
        let left = left.join().expect("left owner panicked");
        let right = right.join().expect("right owner panicked");

        assert_ne!(left, right, "exactly one owner must win the offer CAS");
        let state = cell.snapshot();
        assert_eq!(state.phase(), DemandPhase::Offered);
        assert_eq!(state.generation(), ticket.generation());
        assert_eq!(state.source(), Some(if left { SOURCE_A } else { SOURCE_B }));
    });
}

#[test]
fn destination_cancel_after_offer_invalidates_acceptance_and_grant() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);
        assert!(cell.offer(SOURCE_A, ticket));
        assert!(cancel_before_flight(&cell, ticket));
        assert!(!cell.accept(SOURCE_A, ticket));

        let locations = Mutex::new(RecordLocations::with_source());
        let eligible = AtomicBool::new(true);
        let closed = AtomicBool::new(false);
        let transport = GrantTransport::new();
        assert!(!commit_grant(
            &cell, SOURCE_A, ticket, &eligible, &closed, &locations, &transport,
        ));
        assert_eq!(locations.lock().expect("record locations lock").count(), 1);
        assert_eq!(transport.in_transit.load(Ordering::Acquire), 0);
    });
}

#[test]
fn eligibility_loss_after_acceptance_cancels_before_record_movement() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);
        assert!(cell.offer(SOURCE_A, ticket));
        assert!(cell.accept(SOURCE_A, ticket));

        let locations = Mutex::new(RecordLocations::with_source());
        let eligible = AtomicBool::new(false);
        let closed = AtomicBool::new(false);
        let transport = GrantTransport::new();
        assert!(!commit_grant(
            &cell, SOURCE_A, ticket, &eligible, &closed, &locations, &transport,
        ));
        assert_eq!(
            locations.lock().expect("record locations lock").source,
            Some(RECORD)
        );
        assert_eq!(transport.in_transit.load(Ordering::Acquire), 0);
        assert!(!matches!(
            cell.snapshot().phase(),
            DemandPhase::Accepted | DemandPhase::InFlight
        ));
    });
}

#[test]
fn source_and_destination_close_leave_one_terminal_record_owner() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);
        assert!(cell.offer(SOURCE_A, ticket));
        assert!(cell.accept(SOURCE_A, ticket));

        let locations = Arc::new(Mutex::new(RecordLocations::with_source()));
        let eligible = Arc::new(AtomicBool::new(true));
        let source_closed = Arc::new(AtomicBool::new(false));
        let transport = Arc::new(GrantTransport::new());

        let commit_cell = Arc::clone(&cell);
        let commit_locations = Arc::clone(&locations);
        let commit_eligible = Arc::clone(&eligible);
        let commit_closed = Arc::clone(&source_closed);
        let commit_transport = Arc::clone(&transport);
        let commit = loom::thread::spawn(move || {
            commit_grant(
                &commit_cell,
                SOURCE_A,
                ticket,
                &commit_eligible,
                &commit_closed,
                &commit_locations,
                &commit_transport,
            )
        });

        let close_cell = Arc::clone(&cell);
        let close_locations = Arc::clone(&locations);
        let close_closed = Arc::clone(&source_closed);
        let close = loom::thread::spawn(move || {
            close_source(
                &close_cell,
                SOURCE_A,
                ticket,
                &close_closed,
                &close_locations,
            );
        });

        let _committed = commit.join().expect("owner commit panicked");
        close.join().expect("source close panicked");

        close_destination(&cell, &locations);
        for _ in 0..2 {
            transport.drain(&cell, &locations);
        }

        let locations = locations.lock().expect("record locations lock");
        assert_eq!(locations.count(), 1);
        assert_eq!(locations.terminal, Some(RECORD));
        assert_eq!(transport.in_transit.load(Ordering::Acquire), 0);
        assert_eq!(cell.snapshot().phase(), DemandPhase::Closed);
    });
}

#[test]
fn duplicate_old_grant_notification_is_stale_but_non_authoritative() {
    bounded_model(|| {
        let cell = cell();
        let ticket = published(&cell);
        assert!(cell.offer(SOURCE_A, ticket));
        assert!(cell.accept(SOURCE_A, ticket));

        let locations = Mutex::new(RecordLocations::with_source());
        let eligible = AtomicBool::new(true);
        let closed = AtomicBool::new(false);
        let transport = GrantTransport::new();
        assert!(commit_grant(
            &cell, SOURCE_A, ticket, &eligible, &closed, &locations, &transport,
        ));
        transport.drain(&cell, &locations);
        transport.sender.send(Grant {
            ticket,
            source: SOURCE_A,
            record: None,
        });
        transport.notifications.fetch_add(1, Ordering::Relaxed);
        transport.drain(&cell, &locations);

        let locations = locations.lock().expect("record locations lock");
        assert_eq!(locations.count(), 1);
        assert_eq!(locations.destination, Some(RECORD));
        assert_eq!(transport.stale.load(Ordering::Acquire), 1);
        assert_eq!(transport.notifications.load(Ordering::Acquire), 2);
    });
}

#[test]
fn bounded_generation_exhaustion_refuses_ticket_reuse() {
    bounded_model(|| {
        let cell = cell_at(DEMAND_MAX_GENERATION - 1);
        let first = published(&cell);
        assert!(cancel_before_flight(&cell, first));

        let second = published(&cell);
        assert_eq!(second.generation(), DEMAND_MAX_GENERATION);
        assert_eq!(cell.cancel_open(second), DemandAdvance::Exhausted);
        assert_eq!(cell.snapshot().phase(), DemandPhase::Exhausted);
        assert_eq!(cell.publish(), DemandPublish::Exhausted);
        assert!(!cell.offer(SOURCE_A, first));
        assert!(!cell.offer(SOURCE_A, second));
    });
}
