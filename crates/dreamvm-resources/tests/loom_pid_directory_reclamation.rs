//! Bounded Loom proof for the RA-4 PID-directory lifetime protocol.
//!
//! The production directory and resident layout are intentionally unchanged.
//! This resources-side model isolates the generation-stamped stable slot,
//! pinned route handles, admission reservations, migration, close, and reuse.
//! An admission reservation moves through this file's local mutex-guarded
//! queue model with its payload. A closing entry therefore cannot become
//! `Dead`, and a dead entry cannot become `Vacant`, while an admitted payload
//! remains queued or while any lookup handle remains pinned.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_pid_directory_reclamation
//! ```

#![cfg(loom)]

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

const PID_ID: u32 = 17;
const PAYLOAD: u8 = 29;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Vacant,
    Active,
    Moving,
    Closing,
    Dead,
    Exhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ticket {
    id: u32,
    serial: u32,
    directory_generation: usize,
    route_generation: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Snapshot {
    phase: Phase,
    serial: u32,
    directory_generation: usize,
    route_generation: usize,
    owner: usize,
    destination: Option<usize>,
    pins: usize,
    reservations: usize,
    body_present: bool,
    delivered: usize,
    cleaned: usize,
}

struct Slot {
    phase: Phase,
    serial: u32,
    directory_generation: usize,
    route_generation: usize,
    owner: usize,
    destination: Option<usize>,
    pins: usize,
    reservations: usize,
    body_present: bool,
    delivered: usize,
    cleaned: usize,
}

impl Slot {
    fn ticket(&self) -> Ticket {
        Ticket {
            id: PID_ID,
            serial: self.serial,
            directory_generation: self.directory_generation,
            route_generation: self.route_generation,
        }
    }

    fn matches_pid_generation(&self, ticket: Ticket) -> bool {
        ticket.id == PID_ID
            && ticket.serial == self.serial
            && ticket.directory_generation == self.directory_generation
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            phase: self.phase,
            serial: self.serial,
            directory_generation: self.directory_generation,
            route_generation: self.route_generation,
            owner: self.owner,
            destination: self.destination,
            pins: self.pins,
            reservations: self.reservations,
            body_present: self.body_present,
            delivered: self.delivered,
            cleaned: self.cleaned,
        }
    }
}

struct Directory {
    slot: Mutex<Slot>,
    max_directory_generation: usize,
    max_route_generation: usize,
}

impl Directory {
    fn new(serial: u32, max_directory_generation: usize, max_route_generation: usize) -> Arc<Self> {
        assert!(max_directory_generation >= 1);
        assert!(max_route_generation >= 1);
        Arc::new(Self {
            slot: Mutex::new(Slot {
                phase: Phase::Active,
                serial,
                directory_generation: 1,
                route_generation: 1,
                owner: 0,
                destination: None,
                pins: 0,
                reservations: 0,
                body_present: true,
                delivered: 0,
                cleaned: 0,
            }),
            max_directory_generation,
            max_route_generation,
        })
    }

    fn snapshot(&self) -> Snapshot {
        self.slot.lock().expect("directory slot lock").snapshot()
    }

    fn lookup(directory: &Arc<Self>) -> Option<PinnedRoute> {
        let ticket = {
            let mut slot = directory.slot.lock().expect("directory slot lock");
            if slot.phase != Phase::Active {
                return None;
            }
            slot.pins += 1;
            slot.ticket()
        };
        Some(PinnedRoute {
            directory: Arc::clone(directory),
            ticket,
        })
    }

    fn reserve(directory: &Arc<Self>, route: &PinnedRoute) -> Option<AdmissionReservation> {
        if !Arc::ptr_eq(directory, &route.directory) {
            return None;
        }
        let mut slot = directory.slot.lock().expect("directory slot lock");
        if slot.phase != Phase::Active || slot.ticket() != route.ticket {
            return None;
        }
        slot.reservations += 1;
        Some(AdmissionReservation {
            directory: Arc::clone(directory),
            ticket: route.ticket,
            released: false,
        })
    }

    fn release_pin(&self) {
        let mut slot = self.slot.lock().expect("directory slot lock");
        assert!(slot.pins > 0, "a pin is released exactly once");
        slot.pins -= 1;
    }

    fn release_reservation(&self) {
        let mut slot = self.slot.lock().expect("directory slot lock");
        assert!(
            slot.reservations > 0,
            "an admission reservation is released exactly once"
        );
        slot.reservations -= 1;
    }

    fn begin_move(&self, destination: usize) -> Option<Ticket> {
        let mut slot = self.slot.lock().expect("directory slot lock");
        if slot.phase != Phase::Active || slot.route_generation >= self.max_route_generation {
            return None;
        }
        slot.route_generation += 1;
        slot.phase = Phase::Moving;
        slot.destination = Some(destination);
        Some(slot.ticket())
    }

    fn finish_move(&self, move_ticket: Ticket) -> bool {
        let mut slot = self.slot.lock().expect("directory slot lock");
        if slot.phase != Phase::Moving || slot.ticket() != move_ticket {
            return false;
        }
        slot.owner = slot.destination.take().expect("moving destination");
        slot.phase = Phase::Active;
        true
    }

    fn close(&self) -> bool {
        let mut slot = self.slot.lock().expect("directory slot lock");
        match slot.phase {
            Phase::Active | Phase::Moving => {
                if slot.route_generation < self.max_route_generation {
                    slot.route_generation += 1;
                }
                slot.destination = None;
                slot.phase = Phase::Closing;
                true
            }
            Phase::Closing => true,
            Phase::Vacant | Phase::Dead | Phase::Exhausted => false,
        }
    }

    fn try_finish_close(&self) -> bool {
        let mut slot = self.slot.lock().expect("directory slot lock");
        match slot.phase {
            Phase::Closing if slot.pins == 0 && slot.reservations == 0 => {
                slot.body_present = false;
                slot.phase = Phase::Dead;
                true
            }
            Phase::Dead => true,
            Phase::Closing => false,
            Phase::Vacant | Phase::Active | Phase::Moving | Phase::Exhausted => false,
        }
    }

    fn reclaim(&self) -> bool {
        let mut slot = self.slot.lock().expect("directory slot lock");
        if slot.phase != Phase::Dead || slot.pins != 0 || slot.reservations != 0 {
            return false;
        }
        let Some(next_generation) = slot.directory_generation.checked_add(1) else {
            slot.phase = Phase::Exhausted;
            return false;
        };
        let Some(next_serial) = slot.serial.checked_add(1) else {
            slot.phase = Phase::Exhausted;
            return false;
        };
        if next_generation > self.max_directory_generation {
            slot.phase = Phase::Exhausted;
            return false;
        }
        slot.directory_generation = next_generation;
        slot.serial = next_serial;
        slot.route_generation = 1;
        slot.destination = None;
        slot.phase = Phase::Vacant;
        true
    }

    fn activate(&self, owner: usize) -> Option<Ticket> {
        let mut slot = self.slot.lock().expect("directory slot lock");
        if slot.phase != Phase::Vacant {
            return None;
        }
        slot.owner = owner;
        slot.body_present = true;
        slot.phase = Phase::Active;
        Some(slot.ticket())
    }

    fn consume(&self, mut arrival: Arrival) -> Consume {
        let outcome = {
            let mut slot = self.slot.lock().expect("directory slot lock");
            if arrival.payload != PAYLOAD || !slot.matches_pid_generation(arrival.ticket) {
                Some(ArrivalOutcome::Stale)
            } else {
                match slot.phase {
                    Phase::Active => {
                        slot.delivered += 1;
                        Some(ArrivalOutcome::Delivered)
                    }
                    Phase::Closing => {
                        slot.cleaned += 1;
                        Some(ArrivalOutcome::ExitCleanup)
                    }
                    Phase::Moving => None,
                    Phase::Vacant | Phase::Dead | Phase::Exhausted => Some(ArrivalOutcome::Stale),
                }
            }
        };
        let Some(outcome) = outcome else {
            return Consume::Deferred(arrival);
        };
        arrival
            .reservation
            .take()
            .expect("arrival owns one reservation")
            .release();
        Consume::Settled(outcome)
    }
}

struct PinnedRoute {
    directory: Arc<Directory>,
    ticket: Ticket,
}

impl Drop for PinnedRoute {
    fn drop(&mut self) {
        self.directory.release_pin();
    }
}

struct AdmissionReservation {
    directory: Arc<Directory>,
    ticket: Ticket,
    released: bool,
}

impl AdmissionReservation {
    fn commit(self, sender: &Sender<Arrival>, payload: u8) {
        let ticket = self.ticket;
        sender.send(Arrival {
            ticket,
            payload,
            reservation: Some(self),
        });
    }

    fn release(mut self) {
        self.release_inner();
    }

    fn release_inner(&mut self) {
        if !self.released {
            self.directory.release_reservation();
            self.released = true;
        }
    }
}

impl Drop for AdmissionReservation {
    fn drop(&mut self) {
        self.release_inner();
    }
}

struct Arrival {
    ticket: Ticket,
    payload: u8,
    reservation: Option<AdmissionReservation>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArrivalOutcome {
    Delivered,
    ExitCleanup,
    Stale,
}

enum Consume {
    Settled(ArrivalOutcome),
    Deferred(Arrival),
}

fn bounded_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.max_branches = 180;
    builder.preemption_bound = Some(3);
    builder.check(f);
}

#[test]
fn close_and_reuse_wait_for_pins_and_queued_admission_reservations() {
    bounded_model(|| {
        let directory = Directory::new(4, 4, 6);
        let old_ticket = directory.snapshot();
        let (sender, receiver) = Channel::new();

        let producer_directory = Arc::clone(&directory);
        let producer = loom::thread::spawn(move || {
            let Some(route) = Directory::lookup(&producer_directory) else {
                return false;
            };
            let reservation = Directory::reserve(&producer_directory, &route);
            drop(route);
            let Some(reservation) = reservation else {
                return false;
            };
            reservation.commit(&sender, PAYLOAD);
            true
        });

        assert!(directory.close());
        let first_finish = directory.try_finish_close();
        let committed = producer.join().expect("producer panicked");
        if committed {
            assert!(
                !first_finish,
                "a queued reservation must keep the old body alive"
            );
        }

        let mut cleaned = 0;
        for arrival in receiver.drain() {
            let Consume::Settled(outcome) = directory.consume(arrival) else {
                panic!("a closing entry must not defer old-process cleanup");
            };
            assert_eq!(outcome, ArrivalOutcome::ExitCleanup);
            cleaned += 1;
        }
        assert_eq!(cleaned, usize::from(committed));
        assert!(directory.try_finish_close());
        let dead = directory.snapshot();
        assert_eq!(dead.phase, Phase::Dead);
        assert_eq!(dead.pins, 0);
        assert_eq!(dead.reservations, 0);
        assert!(!dead.body_present);

        assert!(directory.reclaim());
        let vacant = directory.snapshot();
        assert_eq!(vacant.phase, Phase::Vacant);
        assert_eq!(vacant.serial, old_ticket.serial + 1);
        assert_eq!(
            vacant.directory_generation,
            old_ticket.directory_generation + 1
        );

        let replacement = directory.activate(1).expect("reactivate vacant slot");
        assert_ne!(replacement.serial, old_ticket.serial);
        assert_ne!(
            replacement.directory_generation,
            old_ticket.directory_generation
        );
        let active = directory.snapshot();
        assert_eq!(active.phase, Phase::Active);
        assert_eq!(active.delivered, 0);
        assert_eq!(active.cleaned, cleaned);
    });
}

#[test]
fn queued_admission_stays_reserved_while_its_resident_is_moving() {
    bounded_model(|| {
        let directory = Directory::new(0, 4, 6);
        let route = Directory::lookup(&directory).expect("initial route");
        let reservation = Directory::reserve(&directory, &route).expect("admission");
        drop(route);
        let (sender, receiver) = Channel::new();
        reservation.commit(&sender, PAYLOAD);

        let move_ticket = directory.begin_move(1).expect("move starts");
        let arrival = receiver
            .drain()
            .pop()
            .expect("one reserved arrival is queued");
        let Consume::Deferred(arrival) = directory.consume(arrival) else {
            panic!("moving ownership must retain the queued reservation");
        };
        assert_eq!(directory.snapshot().reservations, 1);

        assert!(directory.finish_move(move_ticket));
        let Consume::Settled(outcome) = directory.consume(arrival) else {
            panic!("active destination must settle the queued admission");
        };
        assert_eq!(outcome, ArrivalOutcome::Delivered);
        let active = directory.snapshot();
        assert_eq!(active.owner, 1);
        assert_eq!(active.reservations, 0);
        assert_eq!(active.delivered, 1);
    });
}

#[test]
fn a_live_lookup_pin_holds_the_body_through_close_and_blocks_reclaim() {
    bounded_model(|| {
        let directory = Directory::new(4, 4, 6);
        let route = Directory::lookup(&directory).expect("initial route");
        let before = directory.snapshot();

        // Closing while only a lookup pin is live starts the close but the
        // body survives, and the closing entry refuses reclaim.
        assert!(directory.close());
        assert!(
            !directory.try_finish_close(),
            "a held lookup pin keeps the body alive"
        );
        assert!(!directory.reclaim(), "a closing entry is not reclaimable");
        let closing = directory.snapshot();
        assert_eq!(closing.phase, Phase::Closing);
        assert!(closing.body_present);
        assert_eq!(closing.pins, 1);

        // Once the pin retires, the close completes and reclaim reissues the
        // entry under a fresh identity.
        drop(route);
        assert!(directory.try_finish_close());
        let dead = directory.snapshot();
        assert_eq!(dead.phase, Phase::Dead);
        assert!(directory.reclaim());
        let vacant = directory.snapshot();
        assert_eq!(vacant.phase, Phase::Vacant);
        assert_eq!(vacant.serial, before.serial + 1);
        assert_eq!(vacant.directory_generation, before.directory_generation + 1);
    });
}

#[test]
fn stale_route_is_rejected_and_move_close_race_cannot_resurrect() {
    bounded_model(|| {
        let directory = Directory::new(0, 4, 6);
        let stale = Directory::lookup(&directory).expect("initial route");
        let first_move = directory.begin_move(1).expect("first move");
        assert!(Directory::reserve(&directory, &stale).is_none());
        assert!(directory.finish_move(first_move));
        drop(stale);

        let moving_directory = Arc::clone(&directory);
        let moving = loom::thread::spawn(move || {
            let Some(ticket) = moving_directory.begin_move(0) else {
                return false;
            };
            loom::thread::yield_now();
            moving_directory.finish_move(ticket)
        });

        assert!(directory.close());
        let _move_completed = moving.join().expect("moving owner panicked");
        assert_eq!(directory.snapshot().phase, Phase::Closing);
        assert!(directory.try_finish_close());
        assert_eq!(directory.snapshot().phase, Phase::Dead);
    });
}

#[test]
fn directory_serial_and_route_generations_never_wrap() {
    bounded_model(|| {
        let directory_exhausted = Directory::new(0, 1, 4);
        assert!(directory_exhausted.close());
        assert!(directory_exhausted.try_finish_close());
        assert!(!directory_exhausted.reclaim());
        assert_eq!(directory_exhausted.snapshot().phase, Phase::Exhausted);
        assert!(Directory::lookup(&directory_exhausted).is_none());
        assert!(directory_exhausted.activate(0).is_none());

        let serial_exhausted = Directory::new(u32::MAX, 2, 4);
        assert!(serial_exhausted.close());
        assert!(serial_exhausted.try_finish_close());
        assert!(!serial_exhausted.reclaim());
        assert_eq!(serial_exhausted.snapshot().phase, Phase::Exhausted);

        let route_exhausted = Directory::new(0, 2, 1);
        let before = route_exhausted.snapshot();
        assert!(route_exhausted.begin_move(1).is_none());
        let after = route_exhausted.snapshot();
        assert_eq!(after.phase, Phase::Active);
        assert_eq!(after.route_generation, before.route_generation);
        assert_eq!(after.owner, before.owner);

        // Close also works at the exhausted route generation: it reaches the
        // closing transition without advancing the exhausted route counter.
        assert!(route_exhausted.close());
        let closing = route_exhausted.snapshot();
        assert_eq!(closing.phase, Phase::Closing);
        assert_eq!(closing.route_generation, before.route_generation);
        assert!(route_exhausted.try_finish_close());
        assert_eq!(route_exhausted.snapshot().phase, Phase::Dead);
    });
}
