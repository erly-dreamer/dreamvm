//! Bounded model for the C3 PID-directory lifecycle.
//!
//! Production stores an `Arc<ArrivalCell>` in a live shard entry, replaces it
//! with a `Weak<ArrivalCell>` tombstone at cleanup completion, and lets the
//! final cell pin reclaim that tombstone. Loom 0.7 does not provide `Weak`, so
//! `WeakTombstone` models its essential property directly: it retains exact
//! generation identity but no strong cell reference. The live entry, route
//! lookup pins, movement-flight pins, and close-claim pin all use Loom `Arc`.
//! `owner_alive` models whether the cell's production weak owner back-reference
//! upgrades while the last pin races VM-owner teardown.

#![cfg(loom)]

use loom::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;

const FIRST_GENERATION: usize = 11;
const PRODUCER: usize = 17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SourcePhase {
    PendingSpawn,
    Active,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    PendingSpawn {
        home: u16,
    },
    Active {
        home: u16,
    },
    Moving {
        source_phase: SourcePhase,
        source: u16,
        destination: u16,
    },
    Closing {
        source_phase: SourcePhase,
    },
    Dead {
        source_phase: SourcePhase,
    },
}

impl Phase {
    fn visible(self) -> Option<(SourcePhase, u16)> {
        match self {
            Self::PendingSpawn { home } => Some((SourcePhase::PendingSpawn, home)),
            Self::Active { home } => Some((SourcePhase::Active, home)),
            Self::Moving { .. } | Self::Closing { .. } | Self::Dead { .. } => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CellState {
    epoch: u32,
    phase: Phase,
    close_claimed: bool,
}

struct Producer {
    identity: usize,
    admission_open: AtomicBool,
}

impl Producer {
    fn new(identity: usize) -> Self {
        Self {
            identity,
            admission_open: AtomicBool::new(true),
        }
    }

    fn close(&self) {
        self.admission_open.store(false, Ordering::Release);
    }

    fn admits(&self) -> bool {
        self.admission_open.load(Ordering::Acquire)
    }
}

/// The identity-only payload of the production `Weak<ArrivalCell>` entry.
///
/// It intentionally owns no `Arc<Cell>`. A same-key reserve therefore remains
/// blocked while this marker exists, but the marker cannot keep the cell alive.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WeakTombstone {
    generation: usize,
}

enum Entry {
    Vacant,
    Live(Arc<Cell>),
    Dead(WeakTombstone),
}

struct Core {
    entry: Mutex<Entry>,
    admitted: AtomicUsize,
    admission_releases: AtomicUsize,
    next_generation: AtomicUsize,
    reclamations: AtomicUsize,
    owner_alive: AtomicBool,
}

impl Core {
    fn reclaim(&self, generation: usize) {
        if !self.owner_alive.load(Ordering::Acquire) {
            return;
        }
        let mut entry = self.entry.lock().unwrap();
        if matches!(
            *entry,
            Entry::Dead(WeakTombstone {
                generation: current
            }) if current == generation
        ) {
            *entry = Entry::Vacant;
            self.reclamations.fetch_add(1, Ordering::AcqRel);
        }
    }
}

struct Cell {
    generation: usize,
    producer: Producer,
    state: Mutex<CellState>,
    /// Allocation-stable stand-in for the production weak owner back-reference.
    core: Arc<Core>,
}

impl Drop for Cell {
    fn drop(&mut self) {
        self.core.reclaim(self.generation);
    }
}

struct Directory {
    core: Arc<Core>,
}

impl Directory {
    fn new(phase: SourcePhase, epoch: u32) -> Self {
        let core = Arc::new(Core {
            entry: Mutex::new(Entry::Vacant),
            admitted: AtomicUsize::new(0),
            admission_releases: AtomicUsize::new(0),
            next_generation: AtomicUsize::new(FIRST_GENERATION),
            reclamations: AtomicUsize::new(0),
            owner_alive: AtomicBool::new(true),
        });
        let directory = Self { core };
        assert_eq!(directory.reserve(phase, epoch), Some(FIRST_GENERATION));
        directory
    }

    fn reserve(&self, phase: SourcePhase, epoch: u32) -> Option<usize> {
        let mut entry = self.core.entry.lock().unwrap();
        if !matches!(*entry, Entry::Vacant) {
            return None;
        }
        if self
            .core
            .admitted
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return None;
        }
        let generation = self.core.next_generation.fetch_add(1, Ordering::AcqRel);
        assert_ne!(generation, usize::MAX, "model generations never wrap");
        let phase = match phase {
            SourcePhase::PendingSpawn => Phase::PendingSpawn { home: 0 },
            SourcePhase::Active => Phase::Active { home: 0 },
        };
        *entry = Entry::Live(Arc::new(Cell {
            generation,
            producer: Producer::new(PRODUCER + generation - FIRST_GENERATION),
            state: Mutex::new(CellState {
                epoch,
                phase,
                close_claimed: false,
            }),
            core: Arc::clone(&self.core),
        }));
        Some(generation)
    }

    fn resolve(&self) -> Option<LookupPin> {
        let entry = self.core.entry.lock().unwrap();
        let Entry::Live(cell) = &*entry else {
            return None;
        };
        let snapshot = *cell.state.lock().unwrap();
        if matches!(snapshot.phase, Phase::Closing { .. } | Phase::Dead { .. }) {
            return None;
        }
        Some(LookupPin {
            cell: Arc::clone(cell),
            generation: cell.generation,
            epoch: snapshot.epoch,
            phase: snapshot.phase,
            producer: cell.producer.identity,
        })
    }

    fn begin_movement(&self, observed: LookupPin, destination: u16) -> Result<Flight, Decline> {
        let (source_phase, source) = observed.phase.visible().ok_or(Decline::NotVisible)?;
        if source == destination {
            return Err(Decline::SameDestination);
        }
        let entry = self.core.entry.lock().unwrap();
        let Entry::Live(cell) = &*entry else {
            return Err(Decline::NotLive);
        };
        if !Arc::ptr_eq(cell, &observed.cell) || cell.generation != observed.generation {
            return Err(Decline::StaleGeneration);
        }
        let mut state = cell.state.lock().unwrap();
        if state.epoch != observed.epoch {
            return Err(Decline::StaleEpoch);
        }
        if state.phase.visible() != Some((source_phase, source)) {
            return Err(Decline::NotVisible);
        }
        if cell.producer.identity != observed.producer {
            return Err(Decline::StaleProducer);
        }
        let Some(epoch) = state.epoch.checked_add(1) else {
            cell.producer.close();
            state.phase = Phase::Closing { source_phase };
            state.close_claimed = false;
            return Err(Decline::Exhausted);
        };
        state.epoch = epoch;
        state.phase = Phase::Moving {
            source_phase,
            source,
            destination,
        };
        Ok(Flight {
            core: Arc::clone(&self.core),
            cell: Arc::clone(cell),
            started: StartedMovement {
                generation: cell.generation,
                epoch,
                source_phase,
                source,
                destination,
            },
            active: true,
        })
    }

    fn begin_close(&self) -> Option<CloseClaim> {
        let entry = self.core.entry.lock().unwrap();
        let Entry::Live(cell) = &*entry else {
            return None;
        };
        let mut state = cell.state.lock().unwrap();
        let source_phase = match state.phase {
            Phase::PendingSpawn { .. } => SourcePhase::PendingSpawn,
            Phase::Active { .. } => SourcePhase::Active,
            Phase::Moving { source_phase, .. } | Phase::Closing { source_phase } => source_phase,
            Phase::Dead { .. } => return None,
        };
        if matches!(state.phase, Phase::Closing { .. }) && state.close_claimed {
            return None;
        }
        cell.producer.close();
        state.phase = Phase::Closing { source_phase };
        state.close_claimed = true;
        Some(CloseClaim {
            core: Arc::clone(&self.core),
            cell: Arc::clone(cell),
            generation: cell.generation,
            source_phase,
            complete: false,
        })
    }

    fn entry_kind(&self) -> EntryKind {
        match &*self.core.entry.lock().unwrap() {
            Entry::Vacant => EntryKind::Vacant,
            Entry::Live(cell) => EntryKind::Live(cell.generation),
            Entry::Dead(dead) => EntryKind::Dead(dead.generation),
        }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        self.core.owner_alive.store(false, Ordering::Release);
        let mut entry = self.core.entry.lock().unwrap();
        *entry = Entry::Vacant;
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EntryKind {
    Vacant,
    Live(usize),
    Dead(usize),
}

struct LookupPin {
    cell: Arc<Cell>,
    generation: usize,
    epoch: u32,
    phase: Phase,
    producer: usize,
}

impl Clone for LookupPin {
    fn clone(&self) -> Self {
        Self {
            cell: Arc::clone(&self.cell),
            generation: self.generation,
            epoch: self.epoch,
            phase: self.phase,
            producer: self.producer,
        }
    }
}

#[derive(Clone, Copy)]
struct StartedMovement {
    generation: usize,
    epoch: u32,
    source_phase: SourcePhase,
    source: u16,
    destination: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decline {
    NotLive,
    NotVisible,
    StaleGeneration,
    StaleEpoch,
    StaleProducer,
    SameDestination,
    Exhausted,
}

#[derive(Clone, Copy)]
enum MovementFinish {
    Destination,
    Source,
}

struct Flight {
    core: Arc<Core>,
    cell: Arc<Cell>,
    started: StartedMovement,
    active: bool,
}

impl Flight {
    fn try_finish(
        core: &Core,
        cell: &Arc<Cell>,
        started: StartedMovement,
        how: MovementFinish,
    ) -> bool {
        let entry = core.entry.lock().unwrap();
        let Entry::Live(current) = &*entry else {
            return false;
        };
        if !Arc::ptr_eq(current, cell) || current.generation != started.generation {
            return false;
        }
        let mut state = cell.state.lock().unwrap();
        if state.epoch != started.epoch
            || state.phase
                != (Phase::Moving {
                    source_phase: started.source_phase,
                    source: started.source,
                    destination: started.destination,
                })
        {
            return false;
        }
        let home = match how {
            MovementFinish::Destination => started.destination,
            MovementFinish::Source => started.source,
        };
        state.phase = match started.source_phase {
            SourcePhase::PendingSpawn => Phase::PendingSpawn { home },
            SourcePhase::Active => Phase::Active { home },
        };
        true
    }

    fn publish(mut self, how: MovementFinish) {
        assert!(Self::try_finish(&self.core, &self.cell, self.started, how));
        self.active = false;
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let _ = Self::try_finish(&self.core, &self.cell, self.started, MovementFinish::Source);
    }
}

struct CloseClaim {
    core: Arc<Core>,
    cell: Arc<Cell>,
    generation: usize,
    source_phase: SourcePhase,
    complete: bool,
}

impl CloseClaim {
    fn finish(mut self) -> bool {
        let mut entry = self.core.entry.lock().unwrap();
        let Entry::Live(current) = &*entry else {
            return false;
        };
        if !Arc::ptr_eq(current, &self.cell) || current.generation != self.generation {
            return false;
        }
        let mut state = self.cell.state.lock().unwrap();
        if *state
            != (CellState {
                epoch: state.epoch,
                phase: Phase::Closing {
                    source_phase: self.source_phase,
                },
                close_claimed: true,
            })
        {
            return false;
        }
        state.phase = Phase::Dead {
            source_phase: self.source_phase,
        };
        state.close_claimed = false;
        drop(state);
        *entry = Entry::Dead(WeakTombstone {
            generation: self.generation,
        });
        drop(entry);

        assert_eq!(self.core.admitted.fetch_sub(1, Ordering::AcqRel), 1);
        self.core.admission_releases.fetch_add(1, Ordering::AcqRel);
        self.complete = true;
        true
    }
}

impl Drop for CloseClaim {
    fn drop(&mut self) {
        if self.complete {
            return;
        }
        let entry = self.core.entry.lock().unwrap();
        let Entry::Live(current) = &*entry else {
            return;
        };
        if !Arc::ptr_eq(current, &self.cell) {
            return;
        }
        let mut state = self.cell.state.lock().unwrap();
        if matches!(state.phase, Phase::Closing { .. }) {
            state.close_claimed = false;
        }
    }
}

#[test]
fn competing_close_claims_release_once_and_lookup_pin_gates_reuse() {
    loom::model(|| {
        let directory = Arc::new(Directory::new(SourcePhase::Active, 1));
        let pin = directory.resolve().unwrap();

        let first_owner = Arc::clone(&directory);
        let first =
            thread::spawn(move || first_owner.begin_close().is_some_and(CloseClaim::finish));
        let second_owner = Arc::clone(&directory);
        let second =
            thread::spawn(move || second_owner.begin_close().is_some_and(CloseClaim::finish));

        assert_ne!(first.join().unwrap(), second.join().unwrap());
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.core.admission_releases.load(Ordering::Acquire), 1);
        assert_eq!(directory.entry_kind(), EntryKind::Dead(FIRST_GENERATION));
        assert_eq!(directory.reserve(SourcePhase::Active, 1), None);

        drop(pin);
        assert_eq!(directory.entry_kind(), EntryKind::Vacant);
        assert_eq!(
            directory.reserve(SourcePhase::Active, 1),
            Some(FIRST_GENERATION + 1)
        );
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 1);
    });
}

#[test]
fn pending_spawn_movement_destination_restoration_and_abandonment_preserve_phase() {
    loom::model(|| {
        let destination = Directory::new(SourcePhase::PendingSpawn, 1);
        destination
            .begin_movement(destination.resolve().unwrap(), 7)
            .unwrap()
            .publish(MovementFinish::Destination);
        let destination_state = *destination.resolve().unwrap().cell.state.lock().unwrap();
        assert_eq!(destination_state.epoch, 2);
        assert_eq!(destination_state.phase, Phase::PendingSpawn { home: 7 });
        assert_eq!(destination.core.admitted.load(Ordering::Acquire), 1);

        let source = Directory::new(SourcePhase::PendingSpawn, 1);
        source
            .begin_movement(source.resolve().unwrap(), 7)
            .unwrap()
            .publish(MovementFinish::Source);
        let source_state = *source.resolve().unwrap().cell.state.lock().unwrap();
        assert_eq!(source_state.epoch, 2);
        assert_eq!(source_state.phase, Phase::PendingSpawn { home: 0 });

        let abandoned = Directory::new(SourcePhase::PendingSpawn, 1);
        drop(
            abandoned
                .begin_movement(abandoned.resolve().unwrap(), 7)
                .unwrap(),
        );
        let abandoned_state = *abandoned.resolve().unwrap().cell.state.lock().unwrap();
        assert_eq!(abandoned_state.epoch, 2);
        assert_eq!(abandoned_state.phase, Phase::PendingSpawn { home: 0 });
        assert_eq!(abandoned.core.admitted.load(Ordering::Acquire), 1);
        assert_eq!(abandoned.core.admission_releases.load(Ordering::Acquire), 0);
    });
}

#[test]
fn pending_spawn_epoch_exhaustion_closes_fail_closed_and_pin_gates_reuse() {
    loom::model(|| {
        let directory = Directory::new(SourcePhase::PendingSpawn, u32::MAX);
        let retained = directory.resolve().unwrap();
        assert_eq!(
            directory.begin_movement(retained.clone(), 1).err().unwrap(),
            Decline::Exhausted
        );
        assert!(!retained.cell.producer.admits());
        assert_eq!(
            *retained.cell.state.lock().unwrap(),
            CellState {
                epoch: u32::MAX,
                phase: Phase::Closing {
                    source_phase: SourcePhase::PendingSpawn,
                },
                close_claimed: false,
            }
        );
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 1);

        assert!(directory.begin_close().unwrap().finish());
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.reserve(SourcePhase::Active, 1), None);
        drop(retained);
        assert_eq!(directory.entry_kind(), EntryKind::Vacant);
        assert!(directory.reserve(SourcePhase::Active, 1).is_some());
    });
}

#[test]
fn close_keeps_reuse_behind_the_last_movement_flight_pin() {
    loom::model(|| {
        let directory = Arc::new(Directory::new(SourcePhase::Active, 1));
        let flight = directory
            .begin_movement(directory.resolve().unwrap(), 1)
            .unwrap();

        let close_owner = Arc::clone(&directory);
        assert!(
            thread::spawn(move || close_owner.begin_close().unwrap().finish())
                .join()
                .unwrap()
        );
        assert_eq!(directory.entry_kind(), EntryKind::Dead(FIRST_GENERATION));
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.core.admission_releases.load(Ordering::Acquire), 1);
        assert_eq!(
            directory.reserve(SourcePhase::Active, 1),
            None,
            "the movement flight pins its exact Dead generation"
        );

        let drop_flight = thread::spawn(move || drop(flight));
        let raced_reuse = directory.reserve(SourcePhase::Active, 1);
        drop_flight.join().unwrap();
        match raced_reuse {
            Some(generation) => assert_eq!(generation, FIRST_GENERATION + 1),
            None => assert_eq!(
                directory.reserve(SourcePhase::Active, 1),
                Some(FIRST_GENERATION + 1)
            ),
        }
        assert_eq!(directory.core.reclamations.load(Ordering::Acquire), 1);
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 1);
    });
}

#[test]
fn zero_preexisting_pin_close_reclaims_only_after_releasing_entry_lock() {
    loom::model(|| {
        let directory = Directory::new(SourcePhase::Active, 1);
        assert!(directory.begin_close().unwrap().finish());

        assert_eq!(directory.entry_kind(), EntryKind::Vacant);
        assert_eq!(directory.core.reclamations.load(Ordering::Acquire), 1);
        assert_eq!(directory.core.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.core.admission_releases.load(Ordering::Acquire), 1);
    });
}

#[test]
fn concurrent_last_pin_and_vm_owner_drop_tolerate_failed_owner_upgrade() {
    loom::model(|| {
        let directory = Arc::new(Directory::new(SourcePhase::Active, 1));
        let retained = directory.resolve().unwrap();
        assert!(directory.begin_close().unwrap().finish());
        let core = Arc::clone(&directory.core);

        let drop_pin = thread::spawn(move || drop(retained));
        let drop_owner = thread::spawn(move || drop(directory));
        drop_pin.join().unwrap();
        drop_owner.join().unwrap();

        assert!(!core.owner_alive.load(Ordering::Acquire));
        assert!(matches!(*core.entry.lock().unwrap(), Entry::Vacant));
        assert_eq!(core.admission_releases.load(Ordering::Acquire), 1);
        assert!(core.reclamations.load(Ordering::Acquire) <= 1);
    });
}
