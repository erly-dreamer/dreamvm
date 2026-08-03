//! Bounded Loom proof for DREAM's current routing and wake records.
//!
//! The production `InboxProducer`, `InboxDirectory`, process status, and task
//! pool live above this crate and pull Tokio into their dependency graph. That
//! graph cannot compile with loom's synchronization substitutions. This harness
//! therefore mirrors only their concurrency-sensitive records beside the real
//! loom-backed [`Channel`]: the stable producer queue and close bit, the exact
//! `(id, serial)` directory key, the unversioned migration override, and the
//! scheduler owner's status and queue-membership decisions.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-resources \
//!   --test loom_current_routing_wake
//! ```
//!
//! No route epoch, wake sequence, publication frontier, or resident generation
//! appears here because the current runtime has none. The exact-key wrap test
//! records that boundary as a counterexample rather than inventing authority.

#![cfg(loom)]

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use dreamvm_resources::cross_sched::{Channel, Receiver, Sender};
use loom::sync::atomic::{AtomicBool, AtomicUsize};
use loom::sync::{Arc, Mutex, RwLock};

const MESSAGE: u8 = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct LocalPidKey {
    id: u32,
    serial: u32,
}

impl LocalPidKey {
    const fn new(id: u32, serial: u32) -> Self {
        Self { id, serial }
    }
}

/// Mirror of the ordering-relevant `InboxProducer` fields.
///
/// Production keeps `closed` atomic but reads and writes it while holding
/// `staged`, just as this mirror does. `staged_len` retains the production
/// acquire/release empty-drain fast path, so the model checks that optimization
/// rather than replacing it with an always-locked queue.
struct StableProducer {
    staged: Mutex<Vec<u8>>,
    staged_len: AtomicUsize,
    closed: AtomicBool,
}

impl StableProducer {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            staged: Mutex::new(Vec::new()),
            staged_len: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
        })
    }

    fn stage(&self, value: u8) -> bool {
        let mut staged = self.staged.lock().expect("producer staging lock");
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        staged.push(value);
        self.staged_len.store(staged.len(), Ordering::Release);
        true
    }

    fn drain(&self) -> Vec<u8> {
        if self.staged_len.load(Ordering::Acquire) == 0 {
            return Vec::new();
        }
        let mut staged = self.staged.lock().expect("producer staging lock");
        self.staged_len.store(0, Ordering::Release);
        std::mem::take(&mut *staged)
    }

    fn close_and_drain(&self) -> Vec<u8> {
        let mut staged = self.staged.lock().expect("producer staging lock");
        self.closed.store(true, Ordering::Relaxed);
        self.staged_len.store(0, Ordering::Release);
        std::mem::take(&mut *staged)
    }
}

#[derive(Clone)]
struct DirectoryEntry {
    home: usize,
    producer: Arc<StableProducer>,
}

/// One-shard bounded mirror of `InboxDirectory`.
///
/// The production map has several independent shards. One key and one lock are
/// sufficient to exercise publication, stale clone, migration refresh, exit
/// removal, and serial-changing id reuse without adding unrelated permutations.
struct Directory {
    entries: RwLock<HashMap<LocalPidKey, DirectoryEntry>>,
}

impl Directory {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: RwLock::new(HashMap::new()),
        })
    }

    fn get(&self, key: LocalPidKey) -> Option<DirectoryEntry> {
        self.entries
            .read()
            .expect("directory read lock")
            .get(&key)
            .cloned()
    }

    fn set(&self, key: LocalPidKey, home: usize, producer: Arc<StableProducer>) {
        self.entries
            .write()
            .expect("directory write lock")
            .insert(key, DirectoryEntry { home, producer });
    }

    fn remove(&self, key: LocalPidKey) {
        self.entries
            .write()
            .expect("directory write lock")
            .remove(&key);
    }
}

/// One-shard bounded mirror of the current `MigrationOverride`.
///
/// Values are only homes. Deliberately absent: route epoch, owner epoch, or any
/// other version that the current directory does not store.
struct RouteOverrides {
    homes: RwLock<HashMap<LocalPidKey, usize>>,
}

impl RouteOverrides {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            homes: RwLock::new(HashMap::new()),
        })
    }

    fn get(&self, key: LocalPidKey) -> Option<usize> {
        self.homes
            .read()
            .expect("override read lock")
            .get(&key)
            .copied()
    }

    fn set(&self, key: LocalPidKey, home: usize) {
        self.homes
            .write()
            .expect("override write lock")
            .insert(key, home);
    }
}

#[derive(Clone, Copy, Debug)]
struct Wake {
    target: LocalPidKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Running,
    Waiting,
    Runnable,
}

/// Scheduler-owned state. It is never shared between loom threads because the
/// production `Process`, `pending_wakeups`, and `Pool::in_queue` are mutated by
/// one scheduler owner in serial slot order.
struct Resident {
    key: LocalPidKey,
    producer: Arc<StableProducer>,
    inbox: Vec<u8>,
    status: Status,
    in_queue: bool,
    wake_enqueues: usize,
    wake_coalesces: usize,
}

impl Resident {
    fn new(key: LocalPidKey, producer: Arc<StableProducer>, status: Status) -> Self {
        Self {
            key,
            producer,
            inbox: Vec::new(),
            status,
            in_queue: status == Status::Runnable,
            wake_enqueues: 0,
            wake_coalesces: 0,
        }
    }

    fn ingest(&mut self) -> usize {
        let staged = self.producer.drain();
        let count = staged.len();
        self.inbox.extend(staged);
        count
    }

    /// Mirror `pending_wakeups` application plus `Pool::in_queue` coalescing.
    fn apply_wake(&mut self) {
        let _ = self.ingest();
        match self.status {
            Status::Waiting => {
                self.status = Status::Runnable;
                if self.in_queue {
                    self.wake_coalesces += 1;
                } else {
                    self.in_queue = true;
                    self.wake_enqueues += 1;
                }
            }
            Status::Runnable => {
                if self.in_queue {
                    self.wake_coalesces += 1;
                } else {
                    self.in_queue = true;
                    self.wake_enqueues += 1;
                }
            }
            // A running process observes ingested work at its next receive
            // boundary. Its slot-tail park recheck handles a simultaneous park.
            Status::Running => {}
        }
    }

    fn park_and_recheck(&mut self) {
        self.status = Status::Waiting;
        if !self.inbox.is_empty() {
            self.status = Status::Runnable;
            self.in_queue = true;
            self.wake_enqueues += 1;
        }
    }
}

fn wake_channels() -> ([Sender<Wake>; 2], [Receiver<Wake>; 2]) {
    let (tx0, rx0) = Channel::new();
    let (tx1, rx1) = Channel::new();
    ([tx0, tx1], [rx0, rx1])
}

/// Drain one owner's current wake batch.
///
/// A nonresident key with a different override is a stale-home wake and is
/// forwarded. A nonresident key whose override names this owner is retained as
/// an inbound-migration arrival. With no override it is an exited exact pid and
/// is dropped. This is the current scheduler drain classification.
fn drain_home(
    home: usize,
    receiver: &Receiver<Wake>,
    senders: &[Sender<Wake>; 2],
    overrides: &RouteOverrides,
    resident: &mut Option<Resident>,
    inbound: &mut Vec<Wake>,
) {
    for wake in receiver.drain() {
        if let Some(process) = resident.as_mut()
            && process.key == wake.target
        {
            process.apply_wake();
            continue;
        }
        match overrides.get(wake.target) {
            Some(current) if current != home => senders[current].send(wake),
            Some(current) if current == home => inbound.push(wake),
            _ => {}
        }
    }
}

fn bounded_model(f: impl Fn() + Send + Sync + 'static) {
    let mut builder = loom::model::Builder::new();
    builder.max_threads = 3;
    builder.max_branches = 160;
    builder.preemption_bound = Some(3);
    builder.check(f);
}

#[test]
fn stage_drain_and_park_conserve_payload_and_one_queue_token() {
    bounded_model(|| {
        let key = LocalPidKey::new(11, 0);
        let producer = StableProducer::new();
        let directory = Directory::new();
        directory.set(key, 0, Arc::clone(&producer));
        let overrides = RouteOverrides::new();
        let (senders, receivers) = wake_channels();

        let sender_directory = Arc::clone(&directory);
        let wake_tx = senders[0].clone();
        let sender = loom::thread::spawn(move || {
            let route = sender_directory.get(key).expect("live route");
            let admitted = route.producer.stage(MESSAGE);
            if admitted {
                wake_tx.send(Wake { target: key });
            }
            admitted
        });

        let mut resident = Some(Resident::new(key, producer, Status::Running));
        let mut inbound = Vec::new();

        // Slot entry may or may not observe the racing wake. If it does, the
        // running process ingests before its receive result commits the park.
        drain_home(
            0,
            &receivers[0],
            &senders,
            &overrides,
            &mut resident,
            &mut inbound,
        );
        resident
            .as_mut()
            .expect("resident process")
            .park_and_recheck();

        assert!(sender.join().expect("sender panicked"));

        // A wake not seen at the first slot remains queued and drives the next
        // owner slot. Repeated drains model idempotent scheduler settling.
        for _ in 0..2 {
            drain_home(
                0,
                &receivers[0],
                &senders,
                &overrides,
                &mut resident,
                &mut inbound,
            );
        }

        let resident = resident.expect("resident process");
        assert_eq!(resident.inbox, vec![MESSAGE], "payload is conserved once");
        assert_eq!(resident.status, Status::Runnable);
        assert!(
            resident.in_queue,
            "a runnable process retains a queue token"
        );
        assert_eq!(resident.wake_enqueues, 1, "one queue token is published");
        assert!(inbound.is_empty());
    });
}

#[test]
fn stale_home_wake_and_migration_install_conserve_payload_and_queue_token() {
    bounded_model(|| {
        let key = LocalPidKey::new(17, 0);
        let producer = StableProducer::new();
        let directory = Directory::new();
        directory.set(key, 0, Arc::clone(&producer));
        let overrides = RouteOverrides::new();
        let (senders, receivers) = wake_channels();

        let sender_directory = Arc::clone(&directory);
        let sender_wakes = [senders[0].clone(), senders[1].clone()];
        let sender = loom::thread::spawn(move || {
            // The cloned route may remain home 0 after the records start moving.
            let stale_or_current = sender_directory.get(key).expect("live route");
            let admitted = stale_or_current.producer.stage(MESSAGE);
            if admitted {
                sender_wakes[stale_or_current.home].send(Wake { target: key });
            }
            admitted
        });

        let mut old = Some(Resident::new(key, Arc::clone(&producer), Status::Waiting));
        let mut old_inbound = Vec::new();
        let mut new_inbound = Vec::new();

        // A wake that wins before packing is folded into the record that moves.
        drain_home(
            0,
            &receivers[0],
            &senders,
            &overrides,
            &mut old,
            &mut old_inbound,
        );

        // Current source ordering: remove the records, publish the unversioned
        // home override, then route the handoff. The stable producer moves with
        // the resident record while the directory still names the old home.
        let mut moving = old.take().expect("source record");
        overrides.set(key, 1);

        // A stale old-home wake is forwarded. If it reaches the announced
        // destination before seating, the destination retains it by exact key.
        drain_home(
            0,
            &receivers[0],
            &senders,
            &overrides,
            &mut old,
            &mut old_inbound,
        );
        let mut new = None;
        drain_home(
            1,
            &receivers[1],
            &senders,
            &overrides,
            &mut new,
            &mut new_inbound,
        );

        // Destination install refreshes the same stable producer, seats the
        // record, replays retained wakes, then ingests unconditionally. These
        // are the current conservation points that make a stale Wake harmless.
        directory.set(key, 1, Arc::clone(&producer));
        moving.in_queue = moving.status == Status::Runnable;
        new = Some(moving);
        for wake in std::mem::take(&mut new_inbound) {
            if wake.target == key {
                new.as_mut().expect("installed record").apply_wake();
            }
        }
        let installed = new.as_mut().expect("installed record");
        if installed.ingest() != 0 {
            installed.apply_wake();
        }

        assert!(sender.join().expect("sender panicked"));

        // Settle a route cloned before installation and a route cloned after it.
        for _ in 0..2 {
            drain_home(
                0,
                &receivers[0],
                &senders,
                &overrides,
                &mut old,
                &mut old_inbound,
            );
            drain_home(
                1,
                &receivers[1],
                &senders,
                &overrides,
                &mut new,
                &mut new_inbound,
            );
        }

        let installed = new.expect("destination record");
        assert_eq!(installed.inbox, vec![MESSAGE], "payload is conserved once");
        assert_eq!(installed.status, Status::Runnable);
        assert!(
            installed.in_queue,
            "the destination retains one queue token"
        );
        assert_eq!(installed.wake_enqueues, 1, "one queue token is published");
        assert!(
            installed.wake_coalesces <= 2,
            "redundant wakes only coalesce"
        );
        assert!(old.is_none());
        assert!(old_inbound.is_empty());
        assert!(new_inbound.is_empty());
    });
}

#[test]
fn close_exit_and_serial_advance_isolate_stale_route_from_reused_id() {
    bounded_model(|| {
        let old_key = LocalPidKey::new(23, 4);
        let new_key = LocalPidKey::new(23, 5);
        let old_producer = StableProducer::new();
        let directory = Directory::new();
        directory.set(old_key, 0, Arc::clone(&old_producer));
        let stale_route = directory.get(old_key).expect("old route");
        let overrides = RouteOverrides::new();
        let (senders, receivers) = wake_channels();

        let wake_tx = senders[0].clone();
        let sender = loom::thread::spawn(move || {
            let admitted = stale_route.producer.stage(MESSAGE);
            if admitted {
                wake_tx.send(Wake { target: old_key });
            }
            admitted
        });

        // Exit closes under the same producer lock as stage, then drains every
        // entry admitted first and removes the exact directory key.
        let exited_payload = old_producer.close_and_drain();
        directory.remove(old_key);

        // Ordinary numeric-id reuse advances serial. The replacement receives a
        // different exact key and a different stable producer.
        let new_producer = StableProducer::new();
        directory.set(new_key, 0, Arc::clone(&new_producer));
        let mut replacement = Some(Resident::new(new_key, new_producer, Status::Waiting));
        let admitted = sender.join().expect("sender panicked");

        let mut inbound = Vec::new();
        drain_home(
            0,
            &receivers[0],
            &senders,
            &overrides,
            &mut replacement,
            &mut inbound,
        );

        assert_eq!(
            exited_payload.len(),
            usize::from(admitted),
            "every pre-close admission belongs to exit cleanup exactly once"
        );
        if admitted {
            assert_eq!(exited_payload, vec![MESSAGE]);
        }
        let replacement = replacement.expect("replacement process");
        assert!(replacement.inbox.is_empty());
        assert_eq!(replacement.status, Status::Waiting);
        assert!(!replacement.in_queue);
        assert_eq!(replacement.wake_enqueues, 0);
        assert!(inbound.is_empty());
    });
}

#[test]
fn exact_pid_key_wrap_exposes_missing_future_generation_authority() {
    bounded_model(|| {
        let wrapped_key = LocalPidKey::new(29, u32::MAX);
        let old_producer = StableProducer::new();
        let directory = Directory::new();
        directory.set(wrapped_key, 0, Arc::clone(&old_producer));
        let overrides = RouteOverrides::new();
        let (senders, receivers) = wake_channels();

        assert!(old_producer.stage(MESSAGE));
        senders[0].send(Wake {
            target: wrapped_key,
        });
        assert_eq!(old_producer.close_and_drain(), vec![MESSAGE]);
        directory.remove(wrapped_key);

        // After the current generator's 32-bit serial wraps, the visible key is
        // exact-key-identical. With no separate directory generation or wake
        // sequence, the old payload-free wake is indistinguishable from a wake
        // for the replacement and schedules it spuriously.
        let replacement_producer = StableProducer::new();
        directory.set(wrapped_key, 0, Arc::clone(&replacement_producer));
        let mut replacement = Some(Resident::new(
            wrapped_key,
            replacement_producer,
            Status::Waiting,
        ));
        let mut inbound = Vec::new();
        drain_home(
            0,
            &receivers[0],
            &senders,
            &overrides,
            &mut replacement,
            &mut inbound,
        );

        let replacement = replacement.expect("replacement process");
        assert!(replacement.inbox.is_empty(), "old payload was exit-owned");
        assert_eq!(
            replacement.wake_enqueues, 1,
            "counterexample: exact PID key reuse lets an old wake schedule the replacement"
        );
        assert_eq!(replacement.status, Status::Runnable);
        assert!(replacement.in_queue);
    });
}
