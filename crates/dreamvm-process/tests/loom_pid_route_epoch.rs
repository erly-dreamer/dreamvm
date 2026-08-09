//! Bounded model for the C3-D2 exact-route and movement foundation.
//!
//! Production uses the PID shard plus one arrival-cell lock. This deliberately
//! small shadow keeps the complete resolved tuple and terminal state machine so
//! Loom can cover coherent resolution, competing begins, destination
//! activation, source restoration, exact terminalization, and PID reuse.

#![cfg(loom)]

use loom::sync::atomic::{AtomicUsize, Ordering};
use loom::sync::{Arc, Mutex};
use loom::thread;

const PID: u64 = 5;
const GENERATION: u64 = 11;
const PRODUCER: usize = 17;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    PendingSpawn { home: u16 },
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ExactRouteKey {
    pid: u64,
    directory_generation: u64,
    route_epoch: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ResolvedRoute {
    key: ExactRouteKey,
    phase: Phase,
    producer: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RouteRelation {
    Current,
    Superseded,
    NotLive,
    StaleGeneration,
    StaleProducer,
    FutureEpoch,
    CorruptTransition,
    UnexpectedMoving,
}

fn classify_route(observed: ResolvedRoute, current: Option<ResolvedRoute>) -> RouteRelation {
    let Some(current) = current else {
        return RouteRelation::NotLive;
    };
    if observed.key.pid != current.key.pid {
        return RouteRelation::CorruptTransition;
    }
    if observed.key.directory_generation != current.key.directory_generation {
        return RouteRelation::StaleGeneration;
    }
    if observed.producer != current.producer {
        return RouteRelation::StaleProducer;
    }
    if matches!(observed.phase, Phase::Moving { .. })
        || matches!(current.phase, Phase::Moving { .. })
    {
        return RouteRelation::UnexpectedMoving;
    }
    if observed.key.route_epoch > current.key.route_epoch {
        return RouteRelation::FutureEpoch;
    }
    if observed.key.route_epoch == current.key.route_epoch {
        if observed.phase == current.phase {
            return RouteRelation::Current;
        }
        return match (observed.phase, current.phase) {
            (Phase::PendingSpawn { home: old }, Phase::Active { home: new }) if old == new => {
                RouteRelation::Superseded
            }
            _ => RouteRelation::CorruptTransition,
        };
    }
    match (observed.phase, current.phase) {
        (Phase::PendingSpawn { .. } | Phase::Active { .. }, Phase::Active { .. }) => {
            RouteRelation::Superseded
        }
        _ => RouteRelation::CorruptTransition,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StartedMovement {
    key: ExactRouteKey,
    source: u16,
    destination: u16,
    producer: usize,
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

#[derive(Clone, Copy)]
enum Finish {
    Destination,
    Source,
    Terminal,
}

struct Directory {
    state: Mutex<State>,
    admitted: AtomicUsize,
    begins: AtomicUsize,
    destination_activations: AtomicUsize,
    source_restorations: AtomicUsize,
    terminalizations: AtomicUsize,
    terminalization_cleanup_won: AtomicUsize,
    terminalization_already_terminal: AtomicUsize,
    terminalization_cleanup_inconclusive: AtomicUsize,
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
            destination_activations: AtomicUsize::new(0),
            source_restorations: AtomicUsize::new(0),
            terminalizations: AtomicUsize::new(0),
            terminalization_cleanup_won: AtomicUsize::new(0),
            terminalization_already_terminal: AtomicUsize::new(0),
            terminalization_cleanup_inconclusive: AtomicUsize::new(0),
        })
    }

    fn resolve(&self) -> ResolvedRoute {
        let state = *self.state.lock().unwrap();
        assert!(!matches!(state.phase, Phase::Dead));
        ResolvedRoute {
            key: ExactRouteKey {
                pid: PID,
                directory_generation: state.generation,
                route_epoch: state.epoch,
            },
            phase: state.phase,
            producer: state.producer,
        }
    }

    fn begin(
        owner: &Arc<Self>,
        resolved: ResolvedRoute,
        destination: u16,
    ) -> Result<Move, Decline> {
        let Phase::Active { home: source } = resolved.phase else {
            return Err(Decline::NotActive);
        };
        if source == destination {
            return Err(Decline::SameDestination);
        }
        let mut state = owner.state.lock().unwrap();
        if state.generation != resolved.key.directory_generation {
            return Err(Decline::StaleGeneration);
        }
        let Phase::Active { home } = state.phase else {
            return Err(Decline::NotActive);
        };
        if state.epoch != resolved.key.route_epoch {
            return Err(Decline::StaleEpoch);
        }
        if home != source {
            return Err(Decline::StaleSource);
        }
        if state.producer != resolved.producer {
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
            started: StartedMovement {
                key: ExactRouteKey {
                    pid: PID,
                    directory_generation: state.generation,
                    route_epoch: epoch,
                },
                source: home,
                destination,
                producer: resolved.producer,
            },
            active: true,
        })
    }

    fn try_finish(&self, movement: StartedMovement, finish: Finish) -> bool {
        let mut state = self.state.lock().unwrap();
        if movement.key.pid != PID
            || state.generation != movement.key.directory_generation
            || state.epoch != movement.key.route_epoch
            || state.producer != movement.producer
            || state.phase
                != (Phase::Moving {
                    source: movement.source,
                    destination: movement.destination,
                })
        {
            return false;
        }
        match finish {
            Finish::Destination => {
                state.phase = Phase::Active {
                    home: movement.destination,
                };
                self.destination_activations.fetch_add(1, Ordering::AcqRel);
            }
            Finish::Source => {
                state.phase = Phase::Active {
                    home: movement.source,
                };
                self.source_restorations.fetch_add(1, Ordering::AcqRel);
            }
            Finish::Terminal => {
                state.phase = Phase::Dead;
                assert_eq!(self.admitted.fetch_sub(1, Ordering::AcqRel), 1);
                self.terminalizations.fetch_add(1, Ordering::AcqRel);
                self.terminalization_cleanup_won
                    .fetch_add(1, Ordering::AcqRel);
            }
        }
        true
    }

    fn replace_for_resolution(&self) {
        let mut state = self.state.lock().unwrap();
        *state = State {
            generation: GENERATION + 1,
            epoch: 1,
            producer: PRODUCER + 1,
            phase: Phase::PendingSpawn { home: 7 },
        };
    }

    fn advance_active_route(&self) {
        let mut state = self.state.lock().unwrap();
        assert!(matches!(state.phase, Phase::Active { .. }));
        state.epoch += 1;
        state.phase = Phase::Active { home: 7 };
    }

    fn activate_pending_spawn(&self) {
        let mut state = self.state.lock().unwrap();
        let Phase::PendingSpawn { home } = state.phase else {
            panic!("only a pending route can activate");
        };
        state.phase = Phase::Active { home };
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
    started: StartedMovement,
    active: bool,
}

impl Move {
    fn activate(mut self) {
        assert!(self.owner.try_finish(self.started, Finish::Destination));
        self.active = false;
    }

    fn restore(mut self) {
        assert!(self.owner.try_finish(self.started, Finish::Source));
        self.active = false;
    }

    fn into_started(mut self) -> StartedMovement {
        self.active = false;
        self.started
    }
}

impl Drop for Move {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        self.owner.terminalizations.fetch_add(1, Ordering::AcqRel);
        let mut state = self.owner.state.lock().unwrap();
        if state.generation != self.started.key.directory_generation
            || matches!(state.phase, Phase::Dead)
        {
            self.owner
                .terminalization_already_terminal
                .fetch_add(1, Ordering::AcqRel);
            return;
        }
        if state.epoch != self.started.key.route_epoch
            || state.producer != self.started.producer
            || state.phase
                != (Phase::Moving {
                    source: self.started.source,
                    destination: self.started.destination,
                })
        {
            self.owner
                .terminalization_cleanup_inconclusive
                .fetch_add(1, Ordering::AcqRel);
            return;
        }
        state.phase = Phase::Dead;
        assert_eq!(self.owner.admitted.fetch_sub(1, Ordering::AcqRel), 1);
        self.owner
            .terminalization_cleanup_won
            .fetch_add(1, Ordering::AcqRel);
    }
}

#[test]
fn one_cell_read_never_mixes_exact_key_phase_and_producer() {
    loom::model(|| {
        let directory = Directory::active(1);
        let writer = Arc::clone(&directory);
        let replace = thread::spawn(move || writer.replace_for_resolution());
        let reader = Arc::clone(&directory);
        let resolve = thread::spawn(move || reader.resolve());
        replace.join().unwrap();
        let resolved = resolve.join().unwrap();

        let before = ResolvedRoute {
            key: ExactRouteKey {
                pid: PID,
                directory_generation: GENERATION,
                route_epoch: 1,
            },
            phase: Phase::Active { home: 0 },
            producer: PRODUCER,
        };
        let after = ResolvedRoute {
            key: ExactRouteKey {
                pid: PID,
                directory_generation: GENERATION + 1,
                route_epoch: 1,
            },
            phase: Phase::PendingSpawn { home: 7 },
            producer: PRODUCER + 1,
        };
        assert!(resolved == before || resolved == after);
    });
}

#[test]
fn re_resolution_racing_an_active_route_advance_is_current_or_superseded() {
    loom::model(|| {
        let directory = Directory::active(1);
        let observed = directory.resolve();
        let writer = Arc::clone(&directory);
        let advance = thread::spawn(move || writer.advance_active_route());
        let reader = Arc::clone(&directory);
        let classify = thread::spawn(move || classify_route(observed, Some(reader.resolve())));
        advance.join().unwrap();
        let relation = classify.join().unwrap();
        assert!(matches!(
            relation,
            RouteRelation::Current | RouteRelation::Superseded
        ));
    });
}

#[test]
fn re_resolution_racing_pending_activation_accepts_the_same_epoch_transition() {
    loom::model(|| {
        let directory = Directory::active(1);
        directory.state.lock().unwrap().phase = Phase::PendingSpawn { home: 0 };
        let observed = directory.resolve();
        let writer = Arc::clone(&directory);
        let activate = thread::spawn(move || writer.activate_pending_spawn());
        let reader = Arc::clone(&directory);
        let classify = thread::spawn(move || classify_route(observed, Some(reader.resolve())));
        activate.join().unwrap();
        let relation = classify.join().unwrap();
        assert!(matches!(
            relation,
            RouteRelation::Current | RouteRelation::Superseded
        ));
    });
}

#[test]
fn re_resolution_racing_replacement_never_accepts_the_new_generation() {
    loom::model(|| {
        let directory = Directory::active(1);
        let observed = directory.resolve();
        let writer = Arc::clone(&directory);
        let replace = thread::spawn(move || writer.replace_for_resolution());
        let reader = Arc::clone(&directory);
        let classify = thread::spawn(move || classify_route(observed, Some(reader.resolve())));
        replace.join().unwrap();
        let relation = classify.join().unwrap();
        assert!(matches!(
            relation,
            RouteRelation::Current | RouteRelation::StaleGeneration
        ));
    });
}

#[test]
fn competing_moves_publish_one_epoch_and_reject_the_old_resolution() {
    loom::model(|| {
        let directory = Directory::active(1);
        let resolved = directory.resolve();

        let first_owner = Arc::clone(&directory);
        let first = thread::spawn(move || {
            Directory::begin(&first_owner, resolved, 1)
                .map(|movement| movement.activate())
                .is_ok()
        });
        let second_owner = Arc::clone(&directory);
        let second = thread::spawn(move || {
            Directory::begin(&second_owner, resolved, 2)
                .map(|movement| movement.activate())
                .is_ok()
        });

        assert_ne!(first.join().unwrap(), second.join().unwrap());
        let state = *directory.state.lock().unwrap();
        assert_eq!(state.epoch, 2);
        assert!(matches!(state.phase, Phase::Active { home: 1 | 2 }));
        assert_eq!(directory.admitted.load(Ordering::Acquire), 1);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.destination_activations.load(Ordering::Acquire), 1);
        assert_eq!(directory.source_restorations.load(Ordering::Acquire), 0);
        assert_eq!(directory.terminalizations.load(Ordering::Acquire), 0);
        assert_eq!(
            Directory::begin(&directory, resolved, 3).err().unwrap(),
            Decline::StaleEpoch
        );
    });
}

#[test]
fn source_restoration_retains_the_incremented_epoch() {
    loom::model(|| {
        let directory = Directory::active(1);
        Directory::begin(&directory, directory.resolve(), 9)
            .unwrap()
            .restore();

        assert_eq!(
            *directory.state.lock().unwrap(),
            State {
                generation: GENERATION,
                epoch: 2,
                producer: PRODUCER,
                phase: Phase::Active { home: 0 },
            }
        );
        assert_eq!(directory.admitted.load(Ordering::Acquire), 1);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.destination_activations.load(Ordering::Acquire), 0);
        assert_eq!(directory.source_restorations.load(Ordering::Acquire), 1);
        assert_eq!(directory.terminalizations.load(Ordering::Acquire), 0);
    });
}

#[test]
fn competing_activation_restoration_and_drop_have_one_terminal() {
    loom::model(|| {
        let directory = Directory::active(1);
        let started = Directory::begin(&directory, directory.resolve(), 9)
            .unwrap()
            .into_started();

        let activation_owner = Arc::clone(&directory);
        let activation =
            thread::spawn(move || activation_owner.try_finish(started, Finish::Destination));
        let restoration_owner = Arc::clone(&directory);
        let restoration =
            thread::spawn(move || restoration_owner.try_finish(started, Finish::Source));
        let drop_owner = Arc::clone(&directory);
        let terminalization =
            thread::spawn(move || drop_owner.try_finish(started, Finish::Terminal));

        let winners = usize::from(activation.join().unwrap())
            + usize::from(restoration.join().unwrap())
            + usize::from(terminalization.join().unwrap());
        assert_eq!(winners, 1);
        let activations = directory.destination_activations.load(Ordering::Acquire);
        let restorations = directory.source_restorations.load(Ordering::Acquire);
        let terminalizations = directory.terminalizations.load(Ordering::Acquire);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(activations + restorations + terminalizations, 1);
        assert_eq!(
            directory
                .terminalization_cleanup_won
                .load(Ordering::Acquire),
            terminalizations
        );
        assert_eq!(
            directory.admitted.load(Ordering::Acquire),
            usize::from(terminalizations == 0)
        );
    });
}

#[test]
fn terminal_epoch_declines_before_mutation_without_aba() {
    loom::model(|| {
        let directory = Directory::active(u32::MAX);
        let resolved = directory.resolve();
        assert_eq!(
            Directory::begin(&directory, resolved, 1).err().unwrap(),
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
        let resolved = directory.resolve();
        drop(Directory::begin(&directory, resolved, 1).unwrap());
        assert_eq!(directory.state.lock().unwrap().phase, Phase::Dead);
        assert_eq!(directory.admitted.load(Ordering::Acquire), 0);
        assert_eq!(directory.begins.load(Ordering::Acquire), 1);
        assert_eq!(directory.destination_activations.load(Ordering::Acquire), 0);
        assert_eq!(directory.source_restorations.load(Ordering::Acquire), 0);
        assert_eq!(directory.terminalizations.load(Ordering::Acquire), 1);
        assert_eq!(
            directory
                .terminalization_cleanup_won
                .load(Ordering::Acquire),
            1
        );
        assert_eq!(
            directory
                .terminalization_already_terminal
                .load(Ordering::Acquire),
            0
        );
        assert_eq!(directory.admitted.load(Ordering::Acquire), 0);
    });
}

#[test]
fn old_move_drop_racing_reinsert_never_cleans_the_new_generation() {
    loom::model(|| {
        let directory = Directory::active(1);
        let movement = Directory::begin(&directory, directory.resolve(), 1).unwrap();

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
        assert_eq!(directory.destination_activations.load(Ordering::Acquire), 0);
        assert_eq!(directory.source_restorations.load(Ordering::Acquire), 0);
        assert_eq!(directory.terminalizations.load(Ordering::Acquire), 1);
        assert_eq!(
            directory
                .terminalization_cleanup_won
                .load(Ordering::Acquire)
                + directory
                    .terminalization_already_terminal
                    .load(Ordering::Acquire),
            1
        );
    });
}
