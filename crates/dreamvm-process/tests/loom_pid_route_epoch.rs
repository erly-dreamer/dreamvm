//! Bounded model for the C3-D2 route-epoch precursor.
//!
//! Production uses the PID shard plus the arrival-cell lock. This deliberately
//! small shadow keeps only the protocol fields so Loom can exhaustively cover
//! competing movement attempts, terminal epochs, and abandoned exact moves.

#![cfg(loom)]

use loom::sync::atomic::{AtomicUsize, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;

const GENERATION: u64 = 11;
const PRODUCER: usize = 17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Active { home: u16 },
    Moving { source: u16, destination: u16 },
    Dead,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct State {
    generation: u64,
    epoch: u32,
    producer: usize,
    phase: Phase,
}

#[derive(Clone, Copy, Debug)]
struct Snapshot {
    generation: u64,
    epoch: u32,
    source: u16,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Decline {
    NotActive,
    StaleGeneration,
    StaleEpoch,
    StaleSource,
    StaleProducer,
    SameDestination,
    Exhausted,
}

struct Directory {
    state: Mutex<State>,
    admitted: AtomicUsize,
    begins: AtomicUsize,
    activations: AtomicUsize,
    abandon_outcomes: AtomicUsize,
    abandon_cleanup_won: AtomicUsize,
    abandon_already_terminal: AtomicUsize,
}

impl Directory {
    fn active(epoch: u32) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                generation: GENERATION,
                epoch,
                producer: PRODUCER,
                phase: Phase::Active { home: 0 },
            }),
            admitted: AtomicUsize::new(1),
            begins: AtomicUsize::new(0),
            activations: AtomicUsize::new(0),
            abandon_outcomes: AtomicUsize::new(0),
            abandon_cleanup_won: AtomicUsize::new(0),
            abandon_already_terminal: AtomicUsize::new(0),
        })
    }

    fn snapshot(&self) -> Snapshot {
        let state = self.state.lock().unwrap();
        let Phase::Active { home } = state.phase else {
            panic!("the model snapshot is taken while active");
        };
        Snapshot {
            generation: state.generation,
            epoch: state.epoch,
            source: home,
        }
    }

    fn begin(
        owner: &Arc<Self>,
        snapshot: Snapshot,
        destination: u16,
        producer: usize,
    ) -> Result<Move, Decline> {
        if snapshot.source == destination {
            return Err(Decline::SameDestination);
        }
        let mut state = owner.state.lock().unwrap();
        if state.generation != snapshot.generation {
            return Err(Decline::StaleGeneration);
        }
        let Phase::Active { home } = state.phase else {
            return Err(Decline::NotActive);
        };
        if state.epoch != snapshot.epoch {
            return Err(Decline::StaleEpoch);
        }
        if home != snapshot.source {
            return Err(Decline::StaleSource);
        }
        if state.producer != producer {
            return Err(Decline::StaleProducer);
        }
        let epoch = state.epoch.checked_add(1).ok_or(Decline::Exhausted)?;
        state.epoch = epoch;
        state.phase = Phase::Moving {
            source: home,
            destination,
        };
        owner.begins.fetch_add(1, Ordering::AcqRel);
        Ok(Move {
            owner: Arc::clone(owner),
            generation: state.generation,
            epoch,
            source: home,
            destination,
            producer,
            active: true,
        })
    }

    fn terminalize_and_reinsert(&self) {
        let mut state = self.state.lock().unwrap();
        if matches!(state.phase, Phase::Moving { .. }) {
            state.phase = Phase::Dead;
            assert_eq!(self.admitted.fetch_sub(1, Ordering::AcqRel), 1);
        }
        assert_eq!(state.phase, Phase::Dead);
        state.generation += 1;
        state.epoch = 1;
        state.producer = PRODUCER + 1;
        state.phase = Phase::Active { home: 7 };
        assert_eq!(self.admitted.fetch_add(1, Ordering::AcqRel), 0);
    }
}

struct Move {
    owner: Arc<Directory>,
    generation: u64,
    epoch: u32,
    source: u16,
    destination: u16,
    producer: usize,
    active: bool,
}

impl Move {
    fn activate(mut self) {
        let mut state = self.owner.state.lock().unwrap();
        assert_eq!(state.generation, self.generation);
        assert_eq!(state.epoch, self.epoch);
        assert_eq!(state.producer, self.producer);
        assert_eq!(
            state.phase,
            Phase::Moving {
                source: self.source,
                destination: self.destination,
            }
        );
        state.phase = Phase::Active {
            home: self.destination,
        };
        self.owner.activations.fetch_add(1, Ordering::AcqRel);
        self.active = false;
    }
}

impl Drop for Move {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.owner.abandon_outcomes.fetch_add(1, Ordering::AcqRel);
        let mut state = self.owner.state.lock().unwrap();
        if state.generation != self.generation || matches!(state.phase, Phase::Dead) {
            self.owner
                .abandon_already_terminal
                .fetch_add(1, Ordering::AcqRel);
            return;
        }
        assert_eq!(state.epoch, self.epoch);
        assert_eq!(state.producer, self.producer);
        assert_eq!(
            state.phase,
            Phase::Moving {
                source: self.source,
                destination: self.destination,
            }
        );
        state.phase = Phase::Dead;
        assert_eq!(self.owner.admitted.fetch_sub(1, Ordering::AcqRel), 1);
        self.owner
            .abandon_cleanup_won
            .fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn competing_moves_publish_one_epoch_and_reject_the_old_snapshot() {
    loom::model(|| {
        let directory = Directory::active(1);
        let snapshot = directory.snapshot();

        let first_owner = Arc::clone(&directory);
        let first = thread::spawn(move || {
            Directory::begin(&first_owner, snapshot, 1, PRODUCER)
                .map(|movement| movement.activate())
                .is_ok()
        });
        let second_owner = Arc::clone(&directory);
        let second = thread::spawn(move || {
            Directory::begin(&second_owner, snapshot, 2, PRODUCER)
                .map(|movement| movement.activate())
                .is_ok()
        });

        assert_ne!(first.join().unwrap(), second.join().unwrap());
        let state = *directory.state.lock().unwrap();
        assert_eq!(state.epoch, 2);
        assert!(matches!(state.phase, Phase::Active { home: 1 | 2 }));
        assert_eq!(directory.admitted.load(Ordering::Acquire), 1);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.activations.load(Ordering::Acquire), 1);
        assert_eq!(directory.abandon_outcomes.load(Ordering::Acquire), 0);
        assert_eq!(
            Directory::begin(&directory, snapshot, 3, PRODUCER)
                .err()
                .unwrap(),
            Decline::StaleEpoch
        );
    });
}

#[test]
fn terminal_epoch_declines_before_mutation_without_aba() {
    loom::model(|| {
        let directory = Directory::active(u32::MAX);
        let snapshot = directory.snapshot();
        assert_eq!(
            Directory::begin(&directory, snapshot, 1, PRODUCER)
                .err()
                .unwrap(),
            Decline::Exhausted
        );
        assert_eq!(
            *directory.state.lock().unwrap(),
            State {
                generation: GENERATION,
                epoch: u32::MAX,
                producer: PRODUCER,
                phase: Phase::Active { home: 0 },
            }
        );
        assert_eq!(directory.admitted.load(Ordering::Acquire), 1);
    });
}

#[test]
fn abandoned_exact_move_terminalizes_and_releases_admission_once() {
    loom::model(|| {
        let directory = Directory::active(1);
        let snapshot = directory.snapshot();
        drop(Directory::begin(&directory, snapshot, 1, PRODUCER).unwrap());
        assert_eq!(directory.state.lock().unwrap().phase, Phase::Dead);
        assert_eq!(directory.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.activations.load(Ordering::Acquire), 0);
        assert_eq!(directory.abandon_outcomes.load(Ordering::Acquire), 1);
        assert_eq!(directory.abandon_cleanup_won.load(Ordering::Acquire), 1);
        assert_eq!(
            directory.abandon_already_terminal.load(Ordering::Acquire),
            0
        );
        assert_eq!(
            Directory::begin(&directory, snapshot, 2, PRODUCER)
                .err()
                .unwrap(),
            Decline::NotActive
        );
        assert_eq!(directory.admitted.load(Ordering::Acquire), 0);
    });
}

#[test]
fn old_move_drop_racing_reinsert_never_cleans_the_new_generation() {
    loom::model(|| {
        let directory = Directory::active(1);
        let snapshot = directory.snapshot();
        let movement = Directory::begin(&directory, snapshot, 1, PRODUCER).unwrap();

        let replacement_owner = Arc::clone(&directory);
        let replacement = thread::spawn(move || replacement_owner.terminalize_and_reinsert());
        let abandonment = thread::spawn(move || drop(movement));
        replacement.join().unwrap();
        abandonment.join().unwrap();

        assert_eq!(
            *directory.state.lock().unwrap(),
            State {
                generation: GENERATION + 1,
                epoch: 1,
                producer: PRODUCER + 1,
                phase: Phase::Active { home: 7 },
            }
        );
        assert_eq!(directory.admitted.load(Ordering::Acquire), 1);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.activations.load(Ordering::Acquire), 0);
        assert_eq!(directory.abandon_outcomes.load(Ordering::Acquire), 1);
        assert_eq!(
            directory.abandon_cleanup_won.load(Ordering::Acquire)
                + directory.abandon_already_terminal.load(Ordering::Acquire),
            1
        );
    });
}
