//! Bounded Loom proof for DREAM's fixed-residency routing and wake records.
//!
//! The production `ArrivalIngress` models multi-scheduler staging, the
//! accepted/observed frontier, seal, and wake states. This harness exercises
//! the real [`ArrivalIngress`] alongside the real loom-backed [`Channel`]:
//! the exact `(id, serial)` directory key, fresh static non-base placement, and the
//! scheduler owner's status and queue-membership decisions.
//!
//! Run with:
//!
//! ```text
//! RUSTFLAGS="--cfg loom" cargo test -p dreamvm-process \
//!   --test loom_current_routing_wake
//! ```
//!
//! The production PID directory owns generation-stamped admission. This model
//! is intentionally narrower: it proves the compatibility wake path around a
//! single exact key and does not model PID allocation or key reuse.

#![cfg(loom)]

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_process::inbox::{
    ArrivalIngress, ArrivalOwnerClaim, ArrivalWakeClaim, PreparedResidentMessageBatch,
    ResidentStagedMessage,
};
use dreamvm_resources::cross_sched::{Channel, Receiver, Sender};
use loom::sync::RwLock;

const MESSAGE: u8 = 7;

fn sender_pid() -> dreamvm_resources::SelectedMessageFrom {
    dreamvm_resources::SelectedMessageFrom::Process(dreamvm_term::Pid::external(
        erly_symbols::Pid::new(erly_symbols::Atom::known("peer@host"), 1, 0, 1),
    ))
}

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

#[derive(Clone)]
struct DirectoryEntry {
    home: usize,
    producer: Arc<ArrivalIngress>,
}

/// One-shard bounded mirror of `InboxDirectory`.
///
/// The production map has several independent shards. One key and one lock are
/// sufficient to exercise publication, stale clone, exit removal, and
/// serial-changing id reuse without adding unrelated permutations.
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

    fn set(&self, key: LocalPidKey, home: usize, producer: Arc<ArrivalIngress>) {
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

/// One-shard bounded mirror of fresh static non-base placement.
///
/// Production prepares capacity before admission and publishes exactly once.
/// Fallible preparation is outside this wake-order model, so `publish_fresh`
/// asserts the same no-replacement invariant at the publication boundary.
struct StaticPlacements {
    homes: RwLock<HashMap<LocalPidKey, usize>>,
}

impl StaticPlacements {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            homes: RwLock::new(HashMap::new()),
        })
    }

    fn get(&self, key: LocalPidKey) -> Option<usize> {
        self.homes
            .read()
            .expect("placement read lock")
            .get(&key)
            .copied()
    }

    fn publish_fresh(&self, key: LocalPidKey, home: usize) {
        let replaced = self
            .homes
            .write()
            .expect("placement write lock")
            .insert(key, home);
        assert!(replaced.is_none(), "static placement must publish fresh");
    }
}

#[derive(Debug)]
struct Wake {
    target: LocalPidKey,
    claim: Option<ArrivalWakeClaim>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Running,
    Waiting,
    Runnable,
}

/// Scheduler-owned state. It is never shared between loom threads because the
/// production resident body, pending wakeups, and Store lane membership are
/// mutated by one scheduler owner in serial slot order.
struct Resident {
    key: LocalPidKey,
    producer: Arc<ArrivalIngress>,
    inbox: Vec<u8>,
    status: Status,
    in_queue: bool,
    wake_enqueues: usize,
    wake_coalesces: usize,
    owner_claim: Option<ArrivalOwnerClaim>,
}

impl Resident {
    fn new(key: LocalPidKey, producer: Arc<ArrivalIngress>, status: Status) -> Self {
        Self {
            key,
            producer,
            inbox: Vec::new(),
            status,
            in_queue: status == Status::Runnable,
            wake_enqueues: 0,
            wake_coalesces: 0,
            owner_claim: None,
        }
    }

    fn ingest(&mut self) -> usize {
        let Some(owner) = self.owner_claim.take().or_else(|| {
            if self.producer.has_staged() {
                self.producer.try_claim_owner()
            } else {
                None
            }
        }) else {
            return 0;
        };
        let mut drain = ArrivalIngress::begin_guarded_resident_drain(owner);
        let mut count = 0;
        while let Some(mut front) = drain.claim_front() {
            let _ = front.take_owned_message();
            count += 1;
            self.inbox.push(MESSAGE);
            front.commit();
        }
        count
    }

    /// Mirror pending-wakeup application plus Store lane coalescing.
    fn apply_wake(&mut self, claim: Option<ArrivalWakeClaim>) {
        if let Some(claim) = claim {
            if self.owner_claim.is_none() {
                self.owner_claim = claim.into_owner_claim();
            }
        }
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
/// A nonresident key with a different static placement is a stale-base-home
/// wake and is forwarded. A nonresident key whose placement names this owner is
/// retained until the already-admitted resident is seated. With no placement
/// it is an exited exact pid and is dropped.
fn drain_home(
    home: usize,
    receiver: &Receiver<Wake>,
    senders: &[Sender<Wake>; 2],
    placements: &StaticPlacements,
    resident: &mut Option<Resident>,
    inbound: &mut Vec<Wake>,
) {
    for wake in receiver.drain() {
        if let Some(process) = resident.as_mut()
            && process.key == wake.target
        {
            process.apply_wake(wake.claim);
            continue;
        }
        match placements.get(wake.target) {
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
        let producer = ArrivalIngress::new(false);
        let directory = Directory::new();
        directory.set(key, 0, Arc::clone(&producer));
        let placements = StaticPlacements::new();
        let (senders, receivers) = wake_channels();

        let sender_directory = Arc::clone(&directory);
        let wake_tx = senders[0].clone();
        let sender = loom::thread::spawn(move || {
            let route = sender_directory.get(key).expect("live route");
            let prepared = PreparedResidentMessageBatch::try_new(
                ResidentStagedMessage::try_from_selected_system_payload(
                    dreamvm_term::OwnedTerm::portable_small(MESSAGE as i64).expect("small int"),
                    sender_pid(),
                )
                .expect("valid system payload"),
            )
            .expect("prepared message batch");
            let commit = route
                .producer
                .begin_prepared_resident_message_commit(prepared);
            let (admitted, wake_claim) = match commit {
                Some(commit) => {
                    let claim = commit.commit();
                    (true, claim)
                }
                None => (false, None),
            };
            if admitted {
                wake_tx.send(Wake {
                    target: key,
                    claim: wake_claim,
                });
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
            &placements,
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
                &placements,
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
fn stale_base_home_wake_and_fresh_non_base_seating_conserve_payload_and_queue_token() {
    bounded_model(|| {
        let key = LocalPidKey::new(17, 0);
        let producer = ArrivalIngress::new(false);
        let directory = Directory::new();
        let placements = StaticPlacements::new();

        // Static placement is prepared and published before the exact live
        // route. The process is admitted directly to home 1 and never moves.
        placements.publish_fresh(key, 1);
        directory.set(key, 1, Arc::clone(&producer));
        let (senders, receivers) = wake_channels();

        let sender_directory = Arc::clone(&directory);
        let stale_base_wake = senders[0].clone();
        let sender = loom::thread::spawn(move || {
            let route = sender_directory.get(key).expect("live route");
            assert_eq!(route.home, 1, "the published owner remains fixed");
            let prepared = PreparedResidentMessageBatch::try_new(
                ResidentStagedMessage::try_from_selected_system_payload(
                    dreamvm_term::OwnedTerm::portable_small(MESSAGE as i64).expect("small int"),
                    sender_pid(),
                )
                .expect("valid system payload"),
            )
            .expect("prepared message batch");
            let commit = route
                .producer
                .begin_prepared_resident_message_commit(prepared);
            let (admitted, wake_claim) = match commit {
                Some(commit) => {
                    let claim = commit.commit();
                    (true, claim)
                }
                None => (false, None),
            };
            if admitted {
                // A compatibility caller may still derive the pure PID home.
                // The owner drain forwards this stale base-home wake through
                // the already-published static placement.
                stale_base_wake.send(Wake {
                    target: key,
                    claim: wake_claim,
                });
            }
            admitted
        });

        let mut base_resident = None;
        let mut base_inbound = Vec::new();
        let mut owner_resident = None;
        let mut owner_inbound = Vec::new();

        // The stale wake may reach either drain before home 1 seats its already
        // admitted resident. Home 1 retains it by exact key until seating.
        drain_home(
            0,
            &receivers[0],
            &senders,
            &placements,
            &mut base_resident,
            &mut base_inbound,
        );
        drain_home(
            1,
            &receivers[1],
            &senders,
            &placements,
            &mut owner_resident,
            &mut owner_inbound,
        );

        owner_resident = Some(Resident::new(key, producer, Status::Waiting));
        for wake in std::mem::take(&mut owner_inbound) {
            if wake.target == key {
                owner_resident
                    .as_mut()
                    .expect("seated resident")
                    .apply_wake(wake.claim);
            }
        }
        let installed = owner_resident.as_mut().expect("seated resident");
        if installed.ingest() != 0 {
            installed.apply_wake(None);
        }

        assert!(sender.join().expect("sender panicked"));

        // Settle a stale wake that lost both pre-seating drains.
        for _ in 0..2 {
            drain_home(
                0,
                &receivers[0],
                &senders,
                &placements,
                &mut base_resident,
                &mut base_inbound,
            );
            drain_home(
                1,
                &receivers[1],
                &senders,
                &placements,
                &mut owner_resident,
                &mut owner_inbound,
            );
        }

        let installed = owner_resident.expect("home 1 resident");
        assert_eq!(installed.inbox, vec![MESSAGE], "payload is conserved once");
        assert_eq!(installed.status, Status::Runnable);
        assert!(installed.in_queue, "the owner retains one queue token");
        assert_eq!(installed.wake_enqueues, 1, "one queue token is published");
        assert!(
            installed.wake_coalesces <= 1,
            "redundant wakes only coalesce"
        );
        assert!(
            base_resident.is_none(),
            "the base home never owns the process"
        );
        assert!(base_inbound.is_empty());
        assert!(owner_inbound.is_empty());
    });
}

#[test]
fn close_exit_and_serial_advance_isolate_stale_route_from_reused_id() {
    bounded_model(|| {
        let old_key = LocalPidKey::new(23, 4);
        let new_key = LocalPidKey::new(23, 5);
        let old_producer = ArrivalIngress::new(false);
        let directory = Directory::new();
        directory.set(old_key, 0, Arc::clone(&old_producer));
        let stale_route = directory.get(old_key).expect("old route");
        let placements = StaticPlacements::new();
        let (senders, receivers) = wake_channels();

        let wake_tx = senders[0].clone();
        let sender = loom::thread::spawn(move || {
            let prepared = PreparedResidentMessageBatch::try_new(
                ResidentStagedMessage::try_from_selected_system_payload(
                    dreamvm_term::OwnedTerm::portable_small(MESSAGE as i64).expect("small int"),
                    sender_pid(),
                )
                .expect("valid system payload"),
            )
            .expect("prepared message batch");
            let commit = stale_route
                .producer
                .begin_prepared_resident_message_commit(prepared);
            let (admitted, wake_claim) = match commit {
                Some(commit) => {
                    let claim = commit.commit();
                    (true, claim)
                }
                None => (false, None),
            };
            if admitted {
                wake_tx.send(Wake {
                    target: old_key,
                    claim: wake_claim,
                });
            }
            admitted
        });

        // Exit closes under the same producer lock as stage, then drains every
        // entry admitted first and removes the exact directory key.
        old_producer.close_admission();
        let exited_payload = if let Some(owner) = old_producer.try_claim_owner() {
            let drain = ArrivalIngress::begin_guarded_resident_drain(owner);
            drain.seal_and_take_staged()
        } else {
            Vec::new()
        };
        directory.remove(old_key);

        // Ordinary numeric-id reuse advances serial. The replacement receives a
        // different exact key and a different stable producer.
        let new_producer = ArrivalIngress::new(false);
        directory.set(new_key, 0, Arc::clone(&new_producer));
        let mut replacement = Some(Resident::new(new_key, new_producer, Status::Waiting));
        let admitted = sender.join().expect("sender panicked");

        let mut inbound = Vec::new();
        drain_home(
            0,
            &receivers[0],
            &senders,
            &placements,
            &mut replacement,
            &mut inbound,
        );

        assert_eq!(
            exited_payload.len(),
            usize::from(admitted),
            "every pre-close admission belongs to exit cleanup exactly once"
        );
        let replacement = replacement.expect("replacement process");
        assert!(replacement.inbox.is_empty());
        assert_eq!(replacement.status, Status::Waiting);
        assert!(!replacement.in_queue);
        assert_eq!(replacement.wake_enqueues, 0);
        assert!(inbound.is_empty());
    });
}
