use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::hint::black_box;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::time::Instant;

type LocalPidKey = u64;
type PidMap<V> = HashMap<LocalPidKey, V, BuildHasherDefault<LocalPidHasher>>;

const BODY_BYTES: usize = 1_392;
const NO_KEY: LocalPidKey = u64::MAX;
const NO_SLOT: u32 = u32::MAX;
const LANES: usize = 4;
const NORMAL: u8 = 2;
const HIGH: u8 = 1;
const KEY_STEP: usize = 1_103_515_247;
const KEY_OFFSET: usize = 12_345;

#[derive(Default)]
struct LocalPidHasher(u64);

impl Hasher for LocalPidHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        let mut value = 0_u64;
        for (shift, byte) in bytes.iter().copied().take(8).enumerate() {
            value |= u64::from(byte) << (shift * 8);
        }
        self.0 = value;
    }

    fn write_u64(&mut self, value: u64) {
        self.0 = value;
    }
}

#[repr(C)]
struct RepresentativeBody {
    bytes: [u8; BODY_BYTES],
}

impl RepresentativeBody {
    fn new(seed: u8) -> Box<Self> {
        Box::new(Self {
            bytes: [seed; BODY_BYTES],
        })
    }

    fn touch(&mut self) -> u64 {
        let first = self.bytes[0];
        let middle = self.bytes[BODY_BYTES / 2];
        let last = self.bytes[BODY_BYTES - 1];
        self.bytes[BODY_BYTES / 2] = middle.wrapping_add(1);
        u64::from(first) + u64::from(middle) + u64::from(last)
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MembershipPhase {
    Parked = 0,
    Queued = 1,
    Leased = 2,
    Closing = 3,
    Vacant = 4,
    RecoveryPending = 5,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MembershipA {
    phase: MembershipPhase,
    lane: u8,
    schedule_count: u8,
    _padding: [u8; 5],
    prev: LocalPidKey,
    next: LocalPidKey,
    lease_generation: u64,
}

impl MembershipA {
    fn parked() -> Self {
        Self {
            phase: MembershipPhase::Parked,
            lane: NORMAL,
            schedule_count: 1,
            _padding: [0; 5],
            prev: NO_KEY,
            next: NO_KEY,
            lease_generation: 0,
        }
    }
}

#[repr(C)]
struct ResidentSlotA {
    directory_generation: u64,
    route_generation: u64,
    body: Option<Box<RepresentativeBody>>,
    membership: MembershipA,
}

#[derive(Clone, Copy)]
struct LaneA {
    head: LocalPidKey,
    tail: LocalPidKey,
}

impl Default for LaneA {
    fn default() -> Self {
        Self {
            head: NO_KEY,
            tail: NO_KEY,
        }
    }
}

struct LeaseA<'store> {
    store: &'store mut ResidentMapA,
    key: LocalPidKey,
    body: Option<Box<RepresentativeBody>>,
    lease_generation: u64,
    _thread_bound: PhantomData<Rc<()>>,
}

impl LeaseA<'_> {
    fn body_mut(&mut self) -> &mut RepresentativeBody {
        self.body.as_deref_mut().expect("armed lease owns body")
    }

    fn take_body(&mut self) -> Box<RepresentativeBody> {
        self.body.take().expect("armed lease owns body")
    }

    fn restore_position(mut self) {
        self.store
            .prevalidate_restore(self.key, self.lease_generation);
        let body = self.take_body();
        self.store.restore_position_parts(self.key, body);
    }

    fn release_tail(mut self, lane: u8) {
        self.store
            .prevalidate_release(self.key, self.lease_generation, lane);
        let body = self.take_body();
        self.store.release_tail_parts(self.key, body, lane);
    }

    fn close_and_reuse(mut self) {
        self.store
            .prevalidate_release(self.key, self.lease_generation, NORMAL);
        let old_generation = self.store.residents[&self.key].directory_generation;
        let new_generation = old_generation
            .checked_add(1)
            .expect("prototype directory generation exhausted");
        let replacement_body = RepresentativeBody::new(new_generation as u8);
        let old_body = self.take_body();
        let mut removed = self
            .store
            .residents
            .remove(&self.key)
            .expect("prevalidated close slot exists");
        removed.membership.phase = MembershipPhase::Closing;
        self.store.residents.insert(
            self.key,
            ResidentSlotA {
                directory_generation: new_generation,
                route_generation: 1,
                body: Some(replacement_body),
                membership: MembershipA::parked(),
            },
        );
        self.store.enqueue_tail(self.key, NORMAL);
        drop(old_body);
        drop(removed);
    }

    fn insert_queued_for_rehash(&mut self, key: LocalPidKey) {
        self.store.residents.insert(
            key,
            ResidentSlotA {
                directory_generation: 1,
                route_generation: 1,
                body: Some(RepresentativeBody::new(key as u8)),
                membership: MembershipA::parked(),
            },
        );
        self.store.enqueue_tail(key, NORMAL);
    }
}

impl Drop for LeaseA<'_> {
    fn drop(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        self.store
            .restore_recovery_pending(self.key, self.lease_generation, body);
    }
}

struct ResidentMapA {
    residents: PidMap<ResidentSlotA>,
    lanes: [LaneA; LANES],
    next_lease_generation: u64,
}

impl ResidentMapA {
    fn with_queued(count: usize) -> Self {
        let mut owner = Self {
            residents: PidMap::with_capacity_and_hasher(count, BuildHasherDefault::default()),
            lanes: [LaneA::default(); LANES],
            next_lease_generation: 1,
        };
        for raw in 1..=count {
            let key = raw as u64;
            owner.residents.insert(
                key,
                ResidentSlotA {
                    directory_generation: 1,
                    route_generation: 1,
                    body: Some(RepresentativeBody::new(key as u8)),
                    membership: MembershipA::parked(),
                },
            );
            owner.enqueue_tail(key, NORMAL);
        }
        owner
    }

    fn enqueue_tail(&mut self, key: LocalPidKey, lane: u8) {
        let lane_index = usize::from(lane);
        let tail = self.lanes[lane_index].tail;
        if tail != NO_KEY {
            self.residents
                .get_mut(&tail)
                .expect("lane tail is resident")
                .membership
                .next = key;
        } else {
            self.lanes[lane_index].head = key;
        }
        let slot = self
            .residents
            .get_mut(&key)
            .expect("queued key is resident");
        slot.membership.phase = MembershipPhase::Queued;
        slot.membership.lane = lane;
        slot.membership.schedule_count = 1;
        slot.membership.prev = tail;
        slot.membership.next = NO_KEY;
        self.lanes[lane_index].tail = key;
    }

    fn withdraw(&mut self, key: LocalPidKey) -> LeaseA<'_> {
        let (lane, prev, next) = {
            let slot = self.residents.get(&key).expect("withdraw key is resident");
            assert_eq!(slot.membership.phase, MembershipPhase::Queued);
            (
                slot.membership.lane,
                slot.membership.prev,
                slot.membership.next,
            )
        };
        let lane_index = usize::from(lane);
        if prev == NO_KEY {
            self.lanes[lane_index].head = next;
        } else {
            self.residents
                .get_mut(&prev)
                .expect("previous queue key is resident")
                .membership
                .next = next;
        }
        if next == NO_KEY {
            self.lanes[lane_index].tail = prev;
        } else {
            self.residents
                .get_mut(&next)
                .expect("next queue key is resident")
                .membership
                .prev = prev;
        }
        let generation = self.next_lease_generation;
        self.next_lease_generation = self
            .next_lease_generation
            .checked_add(1)
            .expect("prototype lease generation exhausted");
        let slot = self
            .residents
            .get_mut(&key)
            .expect("withdraw key remains resident");
        slot.membership.phase = MembershipPhase::Leased;
        slot.membership.lease_generation = generation;
        slot.membership.prev = prev;
        slot.membership.next = next;
        let body = slot.body.take().expect("queued resident owns its body");
        LeaseA {
            store: self,
            key,
            body: Some(body),
            lease_generation: generation,
            _thread_bound: PhantomData,
        }
    }

    fn dequeue(&mut self) -> Option<LeaseA<'_>> {
        let key = self
            .lanes
            .iter()
            .map(|lane| lane.head)
            .find(|key| *key != NO_KEY)?;
        Some(self.withdraw(key))
    }

    fn prevalidate_restore(&self, key: LocalPidKey, lease_generation: u64) {
        let slot = self
            .residents
            .get(&key)
            .expect("leased key remains resident");
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.is_none());
        let lane = &self.lanes[usize::from(slot.membership.lane)];
        if slot.membership.prev == NO_KEY {
            assert_eq!(lane.head, slot.membership.next);
        } else {
            assert_eq!(
                self.residents[&slot.membership.prev].membership.next,
                slot.membership.next
            );
        }
        if slot.membership.next == NO_KEY {
            assert_eq!(lane.tail, slot.membership.prev);
        } else {
            assert_eq!(
                self.residents[&slot.membership.next].membership.prev,
                slot.membership.prev
            );
        }
    }

    fn prevalidate_release(&self, key: LocalPidKey, lease_generation: u64, lane: u8) {
        let slot = self
            .residents
            .get(&key)
            .expect("leased key remains resident");
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.is_none());
        let tail = self.lanes[usize::from(lane)].tail;
        if tail != NO_KEY {
            assert!(self.residents.contains_key(&tail));
        }
    }

    fn restore_position_parts(&mut self, key: LocalPidKey, body: Box<RepresentativeBody>) {
        let (lane, prev, next) = {
            let slot = self
                .residents
                .get(&key)
                .expect("leased key remains resident");
            (
                slot.membership.lane,
                slot.membership.prev,
                slot.membership.next,
            )
        };
        let lane_index = usize::from(lane);
        if prev == NO_KEY {
            self.lanes[lane_index].head = key;
        } else {
            self.residents
                .get_mut(&prev)
                .expect("previous restore key is resident")
                .membership
                .next = key;
        }
        if next == NO_KEY {
            self.lanes[lane_index].tail = key;
        } else {
            self.residents
                .get_mut(&next)
                .expect("next restore key is resident")
                .membership
                .prev = key;
        }
        let slot = self
            .residents
            .get_mut(&key)
            .expect("leased key remains resident");
        slot.body = Some(body);
        slot.membership.phase = MembershipPhase::Queued;
        slot.membership.prev = prev;
        slot.membership.next = next;
    }

    fn release_tail_parts(&mut self, key: LocalPidKey, body: Box<RepresentativeBody>, lane: u8) {
        let slot = self
            .residents
            .get_mut(&key)
            .expect("leased key remains resident");
        slot.body = Some(body);
        slot.membership.phase = MembershipPhase::Parked;
        slot.membership.prev = NO_KEY;
        slot.membership.next = NO_KEY;
        self.enqueue_tail(key, lane);
    }

    fn close_and_reuse(&mut self, key: LocalPidKey) {
        self.withdraw(key).close_and_reuse();
    }

    fn restore_recovery_pending(
        &mut self,
        key: LocalPidKey,
        lease_generation: u64,
        body: Box<RepresentativeBody>,
    ) {
        let slot = self
            .residents
            .get_mut(&key)
            .expect("abnormal drop retains exact slot");
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.replace(body).is_none());
        slot.membership.phase = MembershipPhase::RecoveryPending;
        slot.membership.prev = NO_KEY;
        slot.membership.next = NO_KEY;
    }

    fn recover_pending_to_tail(&mut self, key: LocalPidKey) {
        let slot = self
            .residents
            .get_mut(&key)
            .expect("recovery retains exact slot");
        assert_eq!(slot.membership.phase, MembershipPhase::RecoveryPending);
        assert!(slot.body.is_some());
        slot.membership.phase = MembershipPhase::Parked;
        self.enqueue_tail(key, NORMAL);
    }

    fn checksum(&self) -> u64 {
        self.residents
            .iter()
            .map(|(key, slot)| {
                key ^ slot.directory_generation
                    ^ slot.route_generation
                    ^ slot.membership.lease_generation
                    ^ u64::from(slot.body.as_ref().map_or(0, |body| body.bytes[0]))
            })
            .fold(0, u64::wrapping_add)
    }

    fn lane_keys(&self, lane: u8) -> Vec<LocalPidKey> {
        let lane_index = usize::from(lane);
        let lane_state = self.lanes[lane_index];
        let mut keys = Vec::new();
        let mut previous = NO_KEY;
        let mut current = lane_state.head;
        while current != NO_KEY {
            assert!(keys.len() < self.residents.len(), "lane contains a cycle");
            let slot = self.residents.get(&current).expect("lane key is resident");
            assert_eq!(slot.membership.phase, MembershipPhase::Queued);
            assert_eq!(usize::from(slot.membership.lane), lane_index);
            assert_eq!(slot.membership.prev, previous);
            keys.push(current);
            previous = current;
            current = slot.membership.next;
        }
        assert_eq!(previous, lane_state.tail);
        keys
    }

    fn validate(&self) {
        let mut seen = HashSet::new();
        for lane_index in 0..LANES {
            let lane = self.lanes[lane_index];
            let mut previous = NO_KEY;
            let mut current = lane.head;
            while current != NO_KEY {
                assert!(seen.insert(current), "resident appears in one lane once");
                let slot = self.residents.get(&current).expect("lane key is resident");
                assert_eq!(slot.membership.phase, MembershipPhase::Queued);
                assert_eq!(usize::from(slot.membership.lane), lane_index);
                assert_eq!(slot.membership.prev, previous);
                assert!(slot.body.is_some());
                assert_ne!(slot.directory_generation, 0);
                assert_ne!(slot.route_generation, 0);
                previous = current;
                current = slot.membership.next;
            }
            assert_eq!(previous, lane.tail);
        }
        assert_eq!(seen.len(), self.residents.len());
        for (key, slot) in &self.residents {
            assert!(seen.contains(key));
            assert_eq!(slot.membership.phase, MembershipPhase::Queued);
            assert!(slot.body.is_some());
        }
    }

    fn validate_operation(&self, operation: &str, count: usize, iterations: usize) {
        self.validate();
        let (normal, high) = expected_orders(operation, count, iterations);
        assert_eq!(self.lane_keys(NORMAL), normal);
        assert_eq!(self.lane_keys(HIGH), high);
        assert_eq!(
            self.next_lease_generation,
            expected_next_lease(operation, iterations)
        );
        if operation == "close" {
            assert_eq!(iterations % count, 0);
            let expected_generation = 1 + u64::try_from(iterations / count).unwrap();
            for slot in self.residents.values() {
                assert_eq!(slot.directory_generation, expected_generation);
            }
        } else {
            for slot in self.residents.values() {
                assert_eq!(slot.directory_generation, 1);
            }
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct MembershipB {
    phase: MembershipPhase,
    lane: u8,
    schedule_count: u8,
    _padding: u8,
    prev: u32,
    next: u32,
    lease_generation: u64,
}

impl MembershipB {
    fn parked() -> Self {
        Self {
            phase: MembershipPhase::Parked,
            lane: NORMAL,
            schedule_count: 1,
            _padding: 0,
            prev: NO_SLOT,
            next: NO_SLOT,
            lease_generation: 0,
        }
    }
}

#[repr(C)]
struct ResidentSlotB {
    key: LocalPidKey,
    directory_generation: u64,
    route_generation: u64,
    body: Option<Box<RepresentativeBody>>,
    membership: MembershipB,
    slot_generation: u32,
    free_next: u32,
}

#[derive(Clone, Copy)]
struct LaneB {
    head: u32,
    tail: u32,
}

impl Default for LaneB {
    fn default() -> Self {
        Self {
            head: NO_SLOT,
            tail: NO_SLOT,
        }
    }
}

struct LeaseB<'store> {
    store: &'store mut ResidentMapB,
    slot_id: u32,
    slot_generation: u32,
    body: Option<Box<RepresentativeBody>>,
    lease_generation: u64,
    _thread_bound: PhantomData<Rc<()>>,
}

impl LeaseB<'_> {
    fn body_mut(&mut self) -> &mut RepresentativeBody {
        self.body.as_deref_mut().expect("armed lease owns body")
    }

    fn take_body(&mut self) -> Box<RepresentativeBody> {
        self.body.take().expect("armed lease owns body")
    }

    fn restore_position(mut self) {
        self.store
            .prevalidate_restore(self.slot_id, self.slot_generation, self.lease_generation);
        let body = self.take_body();
        self.store.restore_position_parts(self.slot_id, body);
    }

    fn release_tail(mut self, lane: u8) {
        self.store.prevalidate_release(
            self.slot_id,
            self.slot_generation,
            self.lease_generation,
            lane,
        );
        let body = self.take_body();
        self.store.release_tail_parts(self.slot_id, body, lane);
    }

    fn close_and_reuse(mut self) {
        self.store.prevalidate_release(
            self.slot_id,
            self.slot_generation,
            self.lease_generation,
            NORMAL,
        );
        let key = self.store.arena[self.slot_id as usize].key;
        let old_generation = self.store.arena[self.slot_id as usize].directory_generation;
        let new_generation = old_generation
            .checked_add(1)
            .expect("prototype directory generation exhausted");
        let new_slot_generation = self
            .slot_generation
            .checked_add(1)
            .expect("prototype slot generation exhausted");
        let replacement_body = RepresentativeBody::new(new_generation as u8);
        let old_body = self.take_body();
        let removed = self.store.index.remove(&key);
        debug_assert_eq!(removed, Some(self.slot_id));
        let slot = &mut self.store.arena[self.slot_id as usize];
        slot.body = None;
        slot.membership.phase = MembershipPhase::Vacant;
        slot.free_next = self.store.free_head;
        self.store.free_head = self.slot_id;
        let replacement = self.store.free_head;
        debug_assert_eq!(replacement, self.slot_id);
        let slot = &mut self.store.arena[replacement as usize];
        self.store.free_head = slot.free_next;
        slot.key = key;
        slot.directory_generation = new_generation;
        slot.route_generation = 1;
        slot.body = Some(replacement_body);
        slot.membership = MembershipB::parked();
        slot.slot_generation = new_slot_generation;
        slot.free_next = NO_SLOT;
        let old_index = self.store.index.insert(key, replacement);
        debug_assert!(old_index.is_none());
        self.store.enqueue_tail(replacement, NORMAL);
        drop(old_body);
    }

    fn insert_queued_for_rehash(&mut self, key: LocalPidKey) {
        let slot_id = self.store.insert_resident(key, 1, key as u8);
        self.store.enqueue_tail(slot_id, NORMAL);
    }
}

impl Drop for LeaseB<'_> {
    fn drop(&mut self) {
        let Some(body) = self.body.take() else {
            return;
        };
        self.store.restore_recovery_pending(
            self.slot_id,
            self.slot_generation,
            self.lease_generation,
            body,
        );
    }
}

struct ResidentMapB {
    index: PidMap<u32>,
    arena: Vec<ResidentSlotB>,
    free_head: u32,
    lanes: [LaneB; LANES],
    next_lease_generation: u64,
}

impl ResidentMapB {
    fn with_queued(count: usize) -> Self {
        let mut owner = Self {
            index: PidMap::with_capacity_and_hasher(count, BuildHasherDefault::default()),
            arena: Vec::with_capacity(count),
            free_head: NO_SLOT,
            lanes: [LaneB::default(); LANES],
            next_lease_generation: 1,
        };
        for raw in 1..=count {
            let key = raw as u64;
            let slot_id = owner.insert_resident(key, 1, key as u8);
            owner.enqueue_tail(slot_id, NORMAL);
        }
        owner
    }

    fn insert_resident(&mut self, key: LocalPidKey, directory_generation: u64, seed: u8) -> u32 {
        let slot_id = if self.free_head == NO_SLOT {
            let id = u32::try_from(self.arena.len()).expect("prototype population fits u32");
            self.arena.push(ResidentSlotB {
                key,
                directory_generation,
                route_generation: 1,
                body: Some(RepresentativeBody::new(seed)),
                membership: MembershipB::parked(),
                slot_generation: 1,
                free_next: NO_SLOT,
            });
            id
        } else {
            let id = self.free_head;
            let slot = &mut self.arena[id as usize];
            self.free_head = slot.free_next;
            slot.key = key;
            slot.directory_generation = directory_generation;
            slot.route_generation = 1;
            slot.body = Some(RepresentativeBody::new(seed));
            slot.membership = MembershipB::parked();
            slot.slot_generation = slot
                .slot_generation
                .checked_add(1)
                .expect("slot generation");
            slot.free_next = NO_SLOT;
            id
        };
        assert!(self.index.insert(key, slot_id).is_none());
        slot_id
    }

    fn enqueue_tail(&mut self, slot_id: u32, lane: u8) {
        let lane_index = usize::from(lane);
        let tail = self.lanes[lane_index].tail;
        if tail != NO_SLOT {
            self.arena[tail as usize].membership.next = slot_id;
        } else {
            self.lanes[lane_index].head = slot_id;
        }
        let slot = &mut self.arena[slot_id as usize];
        slot.membership.phase = MembershipPhase::Queued;
        slot.membership.lane = lane;
        slot.membership.schedule_count = 1;
        slot.membership.prev = tail;
        slot.membership.next = NO_SLOT;
        self.lanes[lane_index].tail = slot_id;
    }

    fn slot_for_key(&self, key: LocalPidKey) -> u32 {
        *self.index.get(&key).expect("target key is indexed")
    }

    fn withdraw_slot(&mut self, slot_id: u32) -> LeaseB<'_> {
        let (lane, prev, next, slot_generation) = {
            let slot = &self.arena[slot_id as usize];
            assert_eq!(slot.membership.phase, MembershipPhase::Queued);
            (
                slot.membership.lane,
                slot.membership.prev,
                slot.membership.next,
                slot.slot_generation,
            )
        };
        let lane_index = usize::from(lane);
        if prev == NO_SLOT {
            self.lanes[lane_index].head = next;
        } else {
            self.arena[prev as usize].membership.next = next;
        }
        if next == NO_SLOT {
            self.lanes[lane_index].tail = prev;
        } else {
            self.arena[next as usize].membership.prev = prev;
        }
        let generation = self.next_lease_generation;
        self.next_lease_generation = self
            .next_lease_generation
            .checked_add(1)
            .expect("prototype lease generation exhausted");
        let slot = &mut self.arena[slot_id as usize];
        slot.membership.phase = MembershipPhase::Leased;
        slot.membership.lease_generation = generation;
        slot.membership.prev = prev;
        slot.membership.next = next;
        let body = slot.body.take().expect("queued resident owns its body");
        LeaseB {
            store: self,
            slot_id,
            slot_generation,
            body: Some(body),
            lease_generation: generation,
            _thread_bound: PhantomData,
        }
    }

    fn withdraw_key(&mut self, key: LocalPidKey) -> LeaseB<'_> {
        let slot_id = self.slot_for_key(key);
        self.withdraw_slot(slot_id)
    }

    fn dequeue(&mut self) -> Option<LeaseB<'_>> {
        let slot_id = self
            .lanes
            .iter()
            .map(|lane| lane.head)
            .find(|slot| *slot != NO_SLOT)?;
        Some(self.withdraw_slot(slot_id))
    }

    fn prevalidate_restore(&self, slot_id: u32, slot_generation: u32, lease_generation: u64) {
        let slot = &self.arena[slot_id as usize];
        assert_eq!(slot.slot_generation, slot_generation);
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.is_none());
        let lane = &self.lanes[usize::from(slot.membership.lane)];
        if slot.membership.prev == NO_SLOT {
            assert_eq!(lane.head, slot.membership.next);
        } else {
            assert_eq!(
                self.arena[slot.membership.prev as usize].membership.next,
                slot.membership.next
            );
        }
        if slot.membership.next == NO_SLOT {
            assert_eq!(lane.tail, slot.membership.prev);
        } else {
            assert_eq!(
                self.arena[slot.membership.next as usize].membership.prev,
                slot.membership.prev
            );
        }
    }

    fn prevalidate_release(
        &self,
        slot_id: u32,
        slot_generation: u32,
        lease_generation: u64,
        lane: u8,
    ) {
        let slot = &self.arena[slot_id as usize];
        assert_eq!(slot.slot_generation, slot_generation);
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.is_none());
        let tail = self.lanes[usize::from(lane)].tail;
        if tail != NO_SLOT {
            assert!((tail as usize) < self.arena.len());
            assert_ne!(
                self.arena[tail as usize].membership.phase,
                MembershipPhase::Vacant
            );
        }
    }

    fn restore_position_parts(&mut self, slot_id: u32, body: Box<RepresentativeBody>) {
        let (lane, prev, next) = {
            let slot = &self.arena[slot_id as usize];
            (
                slot.membership.lane,
                slot.membership.prev,
                slot.membership.next,
            )
        };
        let lane_index = usize::from(lane);
        if prev == NO_SLOT {
            self.lanes[lane_index].head = slot_id;
        } else {
            self.arena[prev as usize].membership.next = slot_id;
        }
        if next == NO_SLOT {
            self.lanes[lane_index].tail = slot_id;
        } else {
            self.arena[next as usize].membership.prev = slot_id;
        }
        let slot = &mut self.arena[slot_id as usize];
        slot.body = Some(body);
        slot.membership.phase = MembershipPhase::Queued;
        slot.membership.prev = prev;
        slot.membership.next = next;
    }

    fn release_tail_parts(&mut self, slot_id: u32, body: Box<RepresentativeBody>, lane: u8) {
        let slot = &mut self.arena[slot_id as usize];
        slot.body = Some(body);
        slot.membership.phase = MembershipPhase::Parked;
        slot.membership.prev = NO_SLOT;
        slot.membership.next = NO_SLOT;
        self.enqueue_tail(slot_id, lane);
    }

    fn close_and_reuse(&mut self, key: LocalPidKey) {
        self.withdraw_key(key).close_and_reuse();
    }

    fn restore_recovery_pending(
        &mut self,
        slot_id: u32,
        slot_generation: u32,
        lease_generation: u64,
        body: Box<RepresentativeBody>,
    ) {
        let slot = &mut self.arena[slot_id as usize];
        assert_eq!(slot.slot_generation, slot_generation);
        assert_eq!(slot.membership.phase, MembershipPhase::Leased);
        assert_eq!(slot.membership.lease_generation, lease_generation);
        assert!(slot.body.replace(body).is_none());
        slot.membership.phase = MembershipPhase::RecoveryPending;
        slot.membership.prev = NO_SLOT;
        slot.membership.next = NO_SLOT;
    }

    fn recover_pending_to_tail(&mut self, slot_id: u32) {
        let slot = &mut self.arena[slot_id as usize];
        assert_eq!(slot.membership.phase, MembershipPhase::RecoveryPending);
        assert!(slot.body.is_some());
        slot.membership.phase = MembershipPhase::Parked;
        self.enqueue_tail(slot_id, NORMAL);
    }

    fn checksum(&self) -> u64 {
        self.index
            .iter()
            .map(|(key, slot_id)| {
                let slot = &self.arena[*slot_id as usize];
                key ^ slot.directory_generation
                    ^ slot.route_generation
                    ^ slot.membership.lease_generation
                    ^ u64::from(slot.body.as_ref().map_or(0, |body| body.bytes[0]))
            })
            .fold(0, u64::wrapping_add)
    }

    fn lane_keys(&self, lane: u8) -> Vec<LocalPidKey> {
        let lane_index = usize::from(lane);
        let lane_state = self.lanes[lane_index];
        let mut keys = Vec::new();
        let mut previous = NO_SLOT;
        let mut current = lane_state.head;
        while current != NO_SLOT {
            assert!(keys.len() < self.index.len(), "lane contains a cycle");
            let slot = &self.arena[current as usize];
            assert_eq!(slot.membership.phase, MembershipPhase::Queued);
            assert_eq!(usize::from(slot.membership.lane), lane_index);
            assert_eq!(slot.membership.prev, previous);
            keys.push(slot.key);
            previous = current;
            current = slot.membership.next;
        }
        assert_eq!(previous, lane_state.tail);
        keys
    }

    fn validate(&self) {
        let mut queued = HashSet::new();
        for lane_index in 0..LANES {
            let lane = self.lanes[lane_index];
            let mut previous = NO_SLOT;
            let mut current = lane.head;
            while current != NO_SLOT {
                assert!((current as usize) < self.arena.len());
                assert!(queued.insert(current), "slot appears in one lane once");
                let slot = &self.arena[current as usize];
                assert_eq!(slot.membership.phase, MembershipPhase::Queued);
                assert_eq!(usize::from(slot.membership.lane), lane_index);
                assert_eq!(slot.membership.prev, previous);
                assert!(slot.body.is_some());
                assert_ne!(slot.slot_generation, 0);
                assert_ne!(slot.directory_generation, 0);
                assert_ne!(slot.route_generation, 0);
                previous = current;
                current = slot.membership.next;
            }
            assert_eq!(previous, lane.tail);
        }

        let mut free = HashSet::new();
        let mut current = self.free_head;
        while current != NO_SLOT {
            assert!((current as usize) < self.arena.len());
            assert!(free.insert(current), "free list contains a cycle");
            let slot = &self.arena[current as usize];
            assert_eq!(slot.membership.phase, MembershipPhase::Vacant);
            assert!(slot.body.is_none());
            current = slot.free_next;
        }

        assert_eq!(queued.len(), self.index.len());
        assert_eq!(queued.len() + free.len(), self.arena.len());
        for (key, slot_id) in &self.index {
            assert!(queued.contains(slot_id));
            let slot = &self.arena[*slot_id as usize];
            assert_eq!(*key, slot.key);
            assert!(slot.body.is_some());
        }
        for (slot_id, slot) in self.arena.iter().enumerate() {
            let slot_id = u32::try_from(slot_id).expect("prototype slot fits u32");
            if free.contains(&slot_id) {
                assert!(!self.index.contains_key(&slot.key));
            } else {
                assert_eq!(self.index.get(&slot.key), Some(&slot_id));
            }
        }
    }

    fn validate_operation(&self, operation: &str, count: usize, iterations: usize) {
        self.validate();
        let (normal, high) = expected_orders(operation, count, iterations);
        assert_eq!(self.lane_keys(NORMAL), normal);
        assert_eq!(self.lane_keys(HIGH), high);
        assert_eq!(
            self.next_lease_generation,
            expected_next_lease(operation, iterations)
        );
        if operation == "close" {
            assert_eq!(iterations % count, 0);
            let expected_generation = 1 + u64::try_from(iterations / count).unwrap();
            for slot in &self.arena {
                assert_eq!(slot.directory_generation, expected_generation);
                assert_eq!(
                    slot.slot_generation,
                    u32::try_from(expected_generation).expect("generation fits prototype slot")
                );
            }
        } else {
            for slot in &self.arena {
                assert_eq!(slot.directory_generation, 1);
                assert_eq!(slot.slot_generation, 1);
            }
        }
    }
}

fn expected_next_lease(operation: &str, iterations: usize) -> u64 {
    let leases = match operation {
        "memory" => 0,
        "run" | "withdraw" | "priority" | "close" => iterations,
        "panic" | "abnormal" | "rehash" => 1,
        _ => panic!("unknown operation {operation}"),
    };
    u64::try_from(leases).unwrap().checked_add(1).unwrap()
}

fn expected_orders(
    operation: &str,
    count: usize,
    iterations: usize,
) -> (Vec<LocalPidKey>, Vec<LocalPidKey>) {
    let original = || (1..=count).map(|key| key as u64).collect::<Vec<_>>();
    match operation {
        "memory" | "withdraw" | "panic" => (original(), Vec::new()),
        "abnormal" => {
            let mut normal = (2..=count).map(|key| key as u64).collect::<Vec<_>>();
            normal.push(1);
            (normal, Vec::new())
        }
        "run" => {
            let mut normal = original();
            normal.rotate_left(iterations % count);
            (normal, Vec::new())
        }
        "priority" => {
            assert_eq!(iterations % count, 0);
            let cycle_start = iterations - count;
            let mut normal = Vec::with_capacity(count / 2);
            let mut high = Vec::with_capacity(count / 2);
            for iteration in cycle_start..iterations {
                let key = key_for(iteration, count);
                if priority_lane(iteration, count) == HIGH {
                    high.push(key);
                } else {
                    normal.push(key);
                }
            }
            (normal, high)
        }
        "close" => {
            assert_eq!(iterations % count, 0);
            let cycle_start = iterations - count;
            (
                (cycle_start..iterations)
                    .map(|iteration| key_for(iteration, count))
                    .collect(),
                Vec::new(),
            )
        }
        "rehash" => {
            let mut normal = (2..=(count + iterations))
                .map(|key| key as u64)
                .collect::<Vec<_>>();
            normal.push(1);
            (normal, Vec::new())
        }
        _ => panic!("unknown operation {operation}"),
    }
}

fn key_for(iteration: usize, count: usize) -> LocalPidKey {
    let mixed = iteration.wrapping_mul(KEY_STEP).wrapping_add(KEY_OFFSET);
    u64::try_from(mixed % count + 1).expect("prototype key fits u64")
}

fn priority_lane(iteration: usize, count: usize) -> u8 {
    if (iteration / count + iteration) & 1 == 0 {
        HIGH
    } else {
        NORMAL
    }
}

fn gcd(mut left: usize, mut right: usize) -> usize {
    while right != 0 {
        (left, right) = (right, left % right);
    }
    left
}

fn print_layouts() {
    println!(
        "layout body={} membership_a={} slot_a={} map_bucket_a={} lease_a={} membership_b={} slot_b={} map_bucket_b={} lease_b={}",
        std::mem::size_of::<RepresentativeBody>(),
        std::mem::size_of::<MembershipA>(),
        std::mem::size_of::<ResidentSlotA>(),
        std::mem::size_of::<(LocalPidKey, ResidentSlotA)>(),
        std::mem::size_of::<LeaseA<'static>>(),
        std::mem::size_of::<MembershipB>(),
        std::mem::size_of::<ResidentSlotB>(),
        std::mem::size_of::<(LocalPidKey, u32)>(),
        std::mem::size_of::<LeaseB<'static>>(),
    );
}

fn print_rss() {
    let status = std::fs::read_to_string("/proc/self/status").expect("Linux proc status");
    for name in ["VmRSS:", "VmHWM:"] {
        if let Some(line) = status.lines().find(|line| line.starts_with(name)) {
            println!("{}", line.replace(':', "="));
        }
    }
}

fn run_a(operation: &str, count: usize, iterations: usize, validate: bool) {
    let mut owner = ResidentMapA::with_queued(count);
    let started = Instant::now();
    let mut checksum = 0_u64;
    match operation {
        "memory" => {}
        "run" => {
            for _ in 0..iterations {
                let mut lease = owner.dequeue().expect("runnable resident");
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                lease.release_tail(NORMAL);
            }
        }
        "withdraw" => {
            for iteration in 0..iterations {
                let key = key_for(iteration, count);
                let mut lease = owner.withdraw(key);
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                lease.restore_position();
            }
        }
        "priority" => {
            for iteration in 0..iterations {
                let key = key_for(iteration, count);
                let mut lease = owner.withdraw(key);
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                let lane = priority_lane(iteration, count);
                lease.release_tail(lane);
            }
        }
        "close" => {
            for iteration in 0..iterations {
                owner.close_and_reuse(key_for(iteration, count));
            }
        }
        "panic" => {
            let mut lease = owner.withdraw(1);
            let result = catch_unwind(AssertUnwindSafe(|| {
                checksum = checksum.wrapping_add(lease.body_mut().touch());
                panic!("contained prototype dispatch panic");
            }));
            assert!(result.is_err());
            lease.restore_position();
        }
        "abnormal" => {
            let mut lease = owner.withdraw(1);
            let result = catch_unwind(AssertUnwindSafe(move || {
                black_box(lease.body_mut().touch());
                panic!("prototype panic unwinds through armed lease");
            }));
            assert!(result.is_err());
            owner.recover_pending_to_tail(1);
        }
        "rehash" => {
            let mut lease = owner.withdraw(1);
            let before = (lease.body_mut() as *mut RepresentativeBody) as usize;
            for raw in (count + 1)..=(count + iterations) {
                let key = raw as u64;
                lease.insert_queued_for_rehash(key);
            }
            checksum = checksum.wrapping_add(lease.body_mut().touch());
            let after = (lease.body_mut() as *mut RepresentativeBody) as usize;
            assert_eq!(before, after);
            lease.release_tail(NORMAL);
        }
        _ => panic!("unknown operation {operation}"),
    }
    let elapsed = started.elapsed();
    checksum ^= owner.checksum();
    black_box(&owner);
    print_rss();
    if validate {
        owner.validate_operation(operation, count, iterations);
    }
    println!(
        "result candidate=a operation={operation} residents={} iterations={} elapsed_ns={} checksum={} map_len={} map_capacity={}",
        owner.residents.len(),
        iterations,
        elapsed.as_nanos(),
        black_box(checksum),
        owner.residents.len(),
        owner.residents.capacity(),
    );
}

fn run_b(operation: &str, count: usize, iterations: usize, validate: bool) {
    let mut owner = ResidentMapB::with_queued(count);
    let started = Instant::now();
    let mut checksum = 0_u64;
    match operation {
        "memory" => {}
        "run" => {
            for _ in 0..iterations {
                let mut lease = owner.dequeue().expect("runnable resident");
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                lease.release_tail(NORMAL);
            }
        }
        "withdraw" => {
            for iteration in 0..iterations {
                let key = key_for(iteration, count);
                let mut lease = owner.withdraw_key(key);
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                lease.restore_position();
            }
        }
        "priority" => {
            for iteration in 0..iterations {
                let key = key_for(iteration, count);
                let mut lease = owner.withdraw_key(key);
                checksum = checksum.wrapping_add(black_box(lease.body_mut().touch()));
                let lane = priority_lane(iteration, count);
                lease.release_tail(lane);
            }
        }
        "close" => {
            for iteration in 0..iterations {
                owner.close_and_reuse(key_for(iteration, count));
            }
        }
        "panic" => {
            let mut lease = owner.withdraw_key(1);
            let result = catch_unwind(AssertUnwindSafe(|| {
                checksum = checksum.wrapping_add(lease.body_mut().touch());
                panic!("contained prototype dispatch panic");
            }));
            assert!(result.is_err());
            lease.restore_position();
        }
        "abnormal" => {
            let slot_id = owner.slot_for_key(1);
            let mut lease = owner.withdraw_slot(slot_id);
            let result = catch_unwind(AssertUnwindSafe(move || {
                black_box(lease.body_mut().touch());
                panic!("prototype panic unwinds through armed lease");
            }));
            assert!(result.is_err());
            owner.recover_pending_to_tail(slot_id);
        }
        "rehash" => {
            let mut lease = owner.withdraw_key(1);
            let before = (lease.body_mut() as *mut RepresentativeBody) as usize;
            for raw in (count + 1)..=(count + iterations) {
                let key = raw as u64;
                lease.insert_queued_for_rehash(key);
            }
            checksum = checksum.wrapping_add(lease.body_mut().touch());
            let after = (lease.body_mut() as *mut RepresentativeBody) as usize;
            assert_eq!(before, after);
            lease.release_tail(NORMAL);
        }
        _ => panic!("unknown operation {operation}"),
    }
    let elapsed = started.elapsed();
    checksum ^= owner.checksum();
    black_box(&owner);
    print_rss();
    if validate {
        owner.validate_operation(operation, count, iterations);
    }
    println!(
        "result candidate=b operation={operation} residents={} iterations={} elapsed_ns={} checksum={} index_len={} index_capacity={} arena_len={} arena_capacity={}",
        owner.index.len(),
        iterations,
        elapsed.as_nanos(),
        black_box(checksum),
        owner.index.len(),
        owner.index.capacity(),
        owner.arena.len(),
        owner.arena.capacity(),
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "layout" {
        print_layouts();
        print_rss();
        return;
    }
    assert_eq!(
        args.len(),
        5,
        "usage: prototype CANDIDATE OP RESIDENTS ITERATIONS"
    );
    let candidate = &args[1];
    let operation = &args[2];
    let count: usize = args[3].parse().expect("resident count");
    let iterations: usize = args[4].parse().expect("iteration count");
    let validate =
        std::env::var_os("PROTOTYPE_VALIDATE").as_deref() != Some(std::ffi::OsStr::new("0"));
    assert!(count > 2);
    assert_eq!(
        gcd(KEY_STEP, count),
        1,
        "key step must cover every resident before repeating"
    );
    print_layouts();
    match candidate.as_str() {
        "a" => run_a(operation, count, iterations, validate),
        "b" => run_b(operation, count, iterations, validate),
        _ => panic!("candidate must be a or b"),
    }
}
