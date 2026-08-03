//! Bounded Loom proof for the selected RA-3 owner-granted shadow protocol.
//!
//! The production scheduler is intentionally unchanged. This model isolates a
//! VM-local, generation-stamped demand cell and the existing loom-backed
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

use dreamvm_resources::cross_sched::{Channel, Receiver, Sender};
use loom::sync::atomic::{AtomicBool, AtomicUsize};
use loom::sync::{Arc, Mutex};

const SOURCE_A: usize = 1;
const SOURCE_B: usize = 2;
const RECORD: u8 = 17;
const PHASE_BITS: usize = 3;
const SOURCE_BITS: usize = 2;
const SOURCE_SHIFT: usize = PHASE_BITS;
const GENERATION_SHIFT: usize = PHASE_BITS + SOURCE_BITS;
const PHASE_MASK: usize = (1 << PHASE_BITS) - 1;
const SOURCE_MASK: usize = ((1 << SOURCE_BITS) - 1) << SOURCE_SHIFT;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Phase {
    Idle = 0,
    Demand = 1,
    Offered = 2,
    Accepted = 3,
    InFlight = 4,
    ClosingInFlight = 5,
    Closed = 6,
    Exhausted = 7,
}

impl Phase {
    fn decode(value: usize) -> Self {
        match value & PHASE_MASK {
            0 => Self::Idle,
            1 => Self::Demand,
            2 => Self::Offered,
            3 => Self::Accepted,
            4 => Self::InFlight,
            5 => Self::ClosingInFlight,
            6 => Self::Closed,
            7 => Self::Exhausted,
            _ => unreachable!("phase mask covers every value"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    generation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct State {
    generation: usize,
    phase: Phase,
    source: usize,
}

fn encode(generation: usize, phase: Phase, source: usize) -> usize {
    (generation << GENERATION_SHIFT) | (source << SOURCE_SHIFT) | phase as usize
}

fn decode(value: usize) -> State {
    State {
        generation: value >> GENERATION_SHIFT,
        phase: Phase::decode(value),
        source: (value & SOURCE_MASK) >> SOURCE_SHIFT,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Publish {
    Published(Ticket),
    Coalesced(Ticket),
    Closed,
    Exhausted,
}

struct DemandCell {
    state: AtomicUsize,
    max_generation: usize,
}

impl DemandCell {
    fn new(max_generation: usize) -> Arc<Self> {
        Arc::new(Self {
            state: AtomicUsize::new(encode(0, Phase::Idle, 0)),
            max_generation,
        })
    }

    fn snapshot(&self) -> State {
        decode(self.state.load(Ordering::Acquire))
    }

    fn publish(&self) -> Publish {
        loop {
            let observed = self.state.load(Ordering::Acquire);
            let state = decode(observed);
            match state.phase {
                Phase::Idle => {
                    let ticket = Ticket {
                        generation: state.generation,
                    };
                    let desired = encode(state.generation, Phase::Demand, 0);
                    if self
                        .state
                        .compare_exchange(observed, desired, Ordering::AcqRel, Ordering::Acquire)
                        .is_ok()
                    {
                        return Publish::Published(ticket);
                    }
                }
                Phase::Demand | Phase::Offered | Phase::Accepted | Phase::InFlight => {
                    return Publish::Coalesced(Ticket {
                        generation: state.generation,
                    });
                }
                Phase::ClosingInFlight | Phase::Closed => return Publish::Closed,
                Phase::Exhausted => return Publish::Exhausted,
            }
        }
    }

    fn offer(&self, source: usize, ticket: Ticket) -> bool {
        self.state
            .compare_exchange(
                encode(ticket.generation, Phase::Demand, 0),
                encode(ticket.generation, Phase::Offered, source),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn accept(&self, source: usize, ticket: Ticket) -> bool {
        self.state
            .compare_exchange(
                encode(ticket.generation, Phase::Offered, source),
                encode(ticket.generation, Phase::Accepted, source),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn cancel_before_flight(&self, ticket: Ticket) -> bool {
        loop {
            let observed = self.state.load(Ordering::Acquire);
            let state = decode(observed);
            if state.generation != ticket.generation
                || !matches!(
                    state.phase,
                    Phase::Demand | Phase::Offered | Phase::Accepted
                )
            {
                return false;
            }
            let desired = self.next(state.generation);
            if self
                .state
                .compare_exchange(observed, desired, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return true;
            }
        }
    }

    fn cancel_accepted(&self, source: usize, ticket: Ticket) -> bool {
        self.state
            .compare_exchange(
                encode(ticket.generation, Phase::Accepted, source),
                self.next(ticket.generation),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    fn next(&self, generation: usize) -> usize {
        if generation >= self.max_generation {
            encode(generation, Phase::Exhausted, 0)
        } else {
            encode(generation + 1, Phase::Idle, 0)
        }
    }

    fn close_destination(&self, locations: &Mutex<RecordLocations>) {
        let mut locations = locations.lock().expect("record locations lock");
        loop {
            let observed = self.state.load(Ordering::Acquire);
            let state = decode(observed);
            let desired = match state.phase {
                Phase::InFlight => encode(state.generation, Phase::ClosingInFlight, state.source),
                Phase::ClosingInFlight | Phase::Closed => break,
                Phase::Exhausted => encode(state.generation, Phase::Closed, 0),
                _ => encode(state.generation, Phase::Closed, 0),
            };
            if self
                .state
                .compare_exchange(observed, desired, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
        if let Some(record) = locations.destination.take() {
            assert!(locations.terminal.replace(record).is_none());
        }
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
    ticket: Ticket,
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
                if state.generation != grant.ticket.generation
                    || !matches!(state.phase, Phase::InFlight | Phase::ClosingInFlight)
                    || state.source != grant.source
                {
                    self.stale.fetch_add(1, Ordering::Relaxed);
                }
                continue;
            };

            let mut locations = locations.lock().expect("record locations lock");
            loop {
                let observed = cell.state.load(Ordering::Acquire);
                let state = decode(observed);
                if state.generation != grant.ticket.generation || state.source != grant.source {
                    assert!(locations.source.replace(record).is_none());
                    self.stale.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                match state.phase {
                    Phase::InFlight => {
                        if cell
                            .state
                            .compare_exchange(
                                observed,
                                cell.next(state.generation),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            assert!(locations.destination.replace(record).is_none());
                            break;
                        }
                    }
                    Phase::ClosingInFlight => {
                        if cell
                            .state
                            .compare_exchange(
                                observed,
                                encode(state.generation, Phase::Closed, 0),
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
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
    ticket: Ticket,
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
    if cell
        .state
        .compare_exchange(
            encode(ticket.generation, Phase::Accepted, source),
            encode(ticket.generation, Phase::InFlight, source),
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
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
    ticket: Ticket,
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
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
        assert_eq!(cell.publish(), Publish::Coalesced(ticket));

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
            let phase = producer_cell.snapshot().phase;
            if producer_parked.load(Ordering::Acquire)
                || matches!(
                    phase,
                    Phase::Demand | Phase::Offered | Phase::Accepted | Phase::InFlight
                )
            {
                producer_notified.fetch_add(1, Ordering::Relaxed);
            }
        });

        parked.store(true, Ordering::Release);
        if published.load(Ordering::Acquire) > 0 {
            assert!(cell.cancel_before_flight(ticket));
            handled.store(true, Ordering::Release);
            parked.store(false, Ordering::Release);
        }

        producer.join().expect("producer panicked");
        if !handled.load(Ordering::Acquire) && published.load(Ordering::Acquire) > 0 {
            assert!(notified.load(Ordering::Acquire) > 0);
            cell.cancel_before_flight(ticket);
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
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };

        let left_cell = Arc::clone(&cell);
        let right_cell = Arc::clone(&cell);
        let left = loom::thread::spawn(move || left_cell.offer(SOURCE_A, ticket));
        let right = loom::thread::spawn(move || right_cell.offer(SOURCE_B, ticket));
        let left = left.join().expect("left owner panicked");
        let right = right.join().expect("right owner panicked");

        assert_ne!(left, right, "exactly one owner must win the offer CAS");
        let state = cell.snapshot();
        assert_eq!(state.phase, Phase::Offered);
        assert_eq!(state.generation, ticket.generation);
        assert_eq!(state.source, if left { SOURCE_A } else { SOURCE_B });
    });
}

#[test]
fn destination_cancel_after_offer_invalidates_acceptance_and_grant() {
    bounded_model(|| {
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
        assert!(cell.offer(SOURCE_A, ticket));
        assert!(cell.cancel_before_flight(ticket));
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
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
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
            cell.snapshot().phase,
            Phase::Accepted | Phase::InFlight
        ));
    });
}

#[test]
fn source_and_destination_close_leave_one_terminal_record_owner() {
    bounded_model(|| {
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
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

        cell.close_destination(&locations);
        for _ in 0..2 {
            transport.drain(&cell, &locations);
        }

        let locations = locations.lock().expect("record locations lock");
        assert_eq!(locations.count(), 1);
        assert_eq!(locations.terminal, Some(RECORD));
        assert_eq!(transport.in_transit.load(Ordering::Acquire), 0);
        assert_eq!(cell.snapshot().phase, Phase::Closed);
    });
}

#[test]
fn duplicate_old_grant_notification_is_stale_but_non_authoritative() {
    bounded_model(|| {
        let cell = DemandCell::new(4);
        let ticket = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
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
        let cell = DemandCell::new(1);
        let first = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("first publication must open demand: {other:?}"),
        };
        assert!(cell.cancel_before_flight(first));

        let second = match cell.publish() {
            Publish::Published(ticket) => ticket,
            other => panic!("second publication must use final generation: {other:?}"),
        };
        assert_eq!(second.generation, 1);
        assert!(cell.cancel_before_flight(second));
        assert_eq!(cell.snapshot().phase, Phase::Exhausted);
        assert_eq!(cell.publish(), Publish::Exhausted);
        assert!(!cell.offer(SOURCE_A, first));
        assert!(!cell.offer(SOURCE_A, second));
    });
}
