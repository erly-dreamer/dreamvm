//! VM-wide live-pid view used by cross-scheduler liveness queries.
//!
//! Each scheduler owns only its resident process records, but
//! `erlang:is_process_alive/1` asks about the whole VM. Sibling
//! [`crate::ProcessTable`] values therefore share one [`LiveSet`]. In a
//! multi-scheduler VM the liveness view and [`crate::inbox_directory::InboxDirectory`]
//! are facades over the same publication shards. Fresh publication and exit
//! change membership and routing under one shard lock. Migration changes only
//! the route while retaining membership.
//!
//! The workload is read-heavy, so the set is split across independent
//! `RwLock` shards selected by local pid id. A lookup or lifecycle update locks
//! only one shard. A lookup racing exit observes either side of the serialized
//! update; callers must not use this boolean as a synchronization barrier.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock, RwLock, RwLockWriteGuard, Weak};

use dreamvm_term::{Pid, VmIdentityDomain};

use crate::inbox::InboxProducer;

/// Shard count for the node-global live-pid set.
///
/// Sixteen is a power of two (the shard index is a bitmask, no modulo) and
/// spreads a 32-CPU node's probes across enough independent locks that the
/// per-shard read-side atomic rarely bounces under the realistic any-pid probe
/// mix. The local-pid `id` counter increments by one per spawn, so `id & MASK`
/// distributes consecutive pids round-robin across the shards.
const NUM_SHARDS: usize = 16;
const SHARD_MASK: usize = NUM_SHARDS - 1;

/// Pick the shard that owns `pid`. Local pids have monotonically-increasing
/// `id` values (the `PidGenerator` issues `id = 1, 2, 3, ...`), so the low bits
/// spread them evenly across the shards.
fn shard_of_key(key: LocalLivePidKey) -> usize {
    (key.id as usize) & SHARD_MASK
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct LocalLivePidKey {
    id: u32,
    serial: u32,
}

pub(crate) type DirectoryEntry = (usize, Arc<InboxProducer>);

#[derive(Default)]
struct PublicationShard {
    live: HashSet<LocalLivePidKey>,
    // Route storage is allocated only when a multi-scheduler directory facade
    // is installed. A one-scheduler VM retains one null pointer per shard and
    // creates no route map or route entry.
    #[allow(clippy::box_collection)] // Keep a disabled +S1 shard to one pointer.
    routes: Option<Box<HashMap<LocalLivePidKey, DirectoryEntry>>>,
}

impl PublicationShard {
    fn assert_detached_root_contract(&self) {
        let Self { live, routes } = self;
        let _: &HashSet<LocalLivePidKey> = live;
        let _: &Option<Box<HashMap<LocalLivePidKey, DirectoryEntry>>> = routes;
        let _: fn(&LocalLivePidKey) = LocalLivePidKey::assert_gc_field_contract;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
    }
}

struct ProcessPublication {
    domain: VmIdentityDomain,
    shards: [RwLock<PublicationShard>; NUM_SHARDS],
    native_resource_domain: OnceLock<Arc<dreamvm_resources::NativeResourceDomain>>,
    #[cfg(test)]
    fail_next_reservation: std::sync::atomic::AtomicBool,
}

impl ProcessPublication {
    fn new(domain: VmIdentityDomain) -> Self {
        Self {
            domain,
            shards: core::array::from_fn(|_| RwLock::new(PublicationShard::default())),
            native_resource_domain: OnceLock::new(),
            #[cfg(test)]
            fail_next_reservation: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn assert_detached_root_contract(&self) {
        let Self {
            domain,
            shards,
            native_resource_domain,
            #[cfg(test)]
            fail_next_reservation,
        } = self;
        let _: &VmIdentityDomain = domain;
        let _: &[RwLock<PublicationShard>; NUM_SHARDS] = shards;
        let _: &OnceLock<Arc<dreamvm_resources::NativeResourceDomain>> = native_resource_domain;
        #[cfg(test)]
        let _: &std::sync::atomic::AtomicBool = fail_next_reservation;
        let _: fn(&PublicationShard) = PublicationShard::assert_detached_root_contract;
    }

    fn local_key(&self, pid: &Pid) -> Option<LocalLivePidKey> {
        LocalLivePidKey::for_domain(pid, &self.domain)
    }

    fn enable_routes(&self) {
        for shard in &self.shards {
            let mut guard = shard
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.routes.get_or_insert_with(|| Box::new(HashMap::new()));
        }
    }

    fn prepare_fresh(
        &self,
        pid: &Pid,
        route: Option<DirectoryEntry>,
    ) -> Result<PreparedProcessPublication<'_>, PublicationReservationError> {
        let key = self
            .local_key(pid)
            .expect("process publication only accepts its VM's exact local pids");
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.live.contains(&key) {
            return Err(PublicationReservationError::AlreadyLive);
        }
        if guard
            .routes
            .as_deref()
            .is_some_and(|routes| routes.contains_key(&key))
        {
            return Err(PublicationReservationError::AlreadyRouted);
        }
        if route.is_some() && guard.routes.is_none() {
            return Err(PublicationReservationError::RoutesDisabled);
        }
        #[cfg(test)]
        if self
            .fail_next_reservation
            .swap(false, std::sync::atomic::Ordering::AcqRel)
        {
            return Err(PublicationReservationError::Capacity);
        }
        guard
            .live
            .try_reserve(1)
            .map_err(|_| PublicationReservationError::Capacity)?;
        if route.is_some() {
            guard
                .routes
                .as_mut()
                .expect("route publication was enabled before reservation")
                .try_reserve(1)
                .map_err(|_| PublicationReservationError::Capacity)?;
        }
        Ok(PreparedProcessPublication { guard, key, route })
    }

    fn insert_live(&self, pid: Pid) {
        let key = self
            .local_key(&pid)
            .expect("a VM live set only accepts pids minted by its identity domain");
        self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .live
            .insert(key);
    }

    fn remove(&self, pid: &Pid, notify_resources: bool) -> bool {
        let Some(key) = self.local_key(pid) else {
            return false;
        };
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _route_removed = guard
            .routes
            .as_mut()
            .is_some_and(|routes| routes.remove(&key).is_some());
        let live_removed = guard.live.remove(&key);
        drop(guard);
        if live_removed
            && notify_resources
            && let Some(domain) = self.native_resource_domain.get()
        {
            domain.process_exited(pid);
        }
        live_removed
    }

    fn contains(&self, pid: &Pid) -> bool {
        let Some(key) = self.local_key(pid) else {
            return false;
        };
        self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .live
            .contains(&key)
    }

    fn route(&self, pid: &Pid) -> Option<DirectoryEntry> {
        let key = self.local_key(pid)?;
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .routes
            .as_deref()
            .and_then(|routes| routes.get(&key))
            .cloned()
    }

    fn set_route(
        &self,
        pid: &Pid,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), RouteUpdateError> {
        let key = self
            .local_key(pid)
            .expect("an inbox directory only accepts its VM's exact local pids");
        let mut guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.live.contains(&key) {
            return Err(RouteUpdateError::NotLive);
        }
        let routes = guard
            .routes
            .as_mut()
            .ok_or(RouteUpdateError::RoutesDisabled)?;
        if let Some((current_home, current_producer)) = routes.get_mut(&key) {
            if !Arc::ptr_eq(current_producer, &producer) {
                return Err(RouteUpdateError::StaleProducer);
            }
            *current_home = home;
            return Ok(());
        }
        routes
            .try_reserve(1)
            .map_err(|_| RouteUpdateError::Capacity)?;
        routes.insert(key, (home, producer));
        Ok(())
    }

    fn prepare_route_home_update(
        &self,
        pid: &Pid,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, RouteUpdateError> {
        let key = self
            .local_key(pid)
            .expect("an inbox directory only accepts its VM's exact local pids");
        let guard = self.shards[shard_of_key(key)]
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.live.contains(&key) {
            return Err(RouteUpdateError::NotLive);
        }
        {
            let routes = guard
                .routes
                .as_ref()
                .ok_or(RouteUpdateError::RoutesDisabled)?;
            let Some((_, current_producer)) = routes.get(&key) else {
                return Err(RouteUpdateError::MissingRoute);
            };
            if !Arc::ptr_eq(current_producer, producer) {
                return Err(RouteUpdateError::StaleProducer);
            }
        }
        Ok(PreparedRouteHomeUpdate { guard, key })
    }

    #[cfg(test)]
    fn publication_presence(&self, pid: &Pid) -> (bool, bool) {
        let Some(key) = self.local_key(pid) else {
            return (false, false);
        };
        let guard = self.shards[shard_of_key(key)]
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            guard.live.contains(&key),
            guard
                .routes
                .as_deref()
                .is_some_and(|routes| routes.contains_key(&key)),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PublicationReservationError {
    AlreadyLive,
    AlreadyRouted,
    RoutesDisabled,
    Capacity,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RouteUpdateError {
    NotLive,
    MissingRoute,
    StaleProducer,
    RoutesDisabled,
    Capacity,
}

/// A fallible fresh-process publication whose visible tail is infallible.
///
/// The reservation holds the exact pid shard while the caller finishes local
/// installation. Dropping it publishes nothing. [`Self::publish`] inserts live
/// membership and the optional multi-scheduler route before releasing the
/// shard, so a lookup sees the state before or after the complete transition.
#[must_use = "dropping a prepared process publication leaves the pid unpublished"]
pub(crate) struct PreparedProcessPublication<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
    route: Option<DirectoryEntry>,
}

/// A validated migration-home update which retains the exact publication
/// shard until the destination finishes seating the resident.
pub(crate) struct PreparedRouteHomeUpdate<'a> {
    guard: RwLockWriteGuard<'a, PublicationShard>,
    key: LocalLivePidKey,
}

impl PreparedRouteHomeUpdate<'_> {
    pub(crate) fn publish(mut self, home: usize) {
        let (current_home, _) = self
            .guard
            .routes
            .as_mut()
            .and_then(|routes| routes.get_mut(&self.key))
            .expect("a prepared migration route remains present while locked");
        *current_home = home;
    }
}

impl PreparedProcessPublication<'_> {
    pub(crate) fn publish(mut self) {
        // Capacity for both inserts was reserved while this same write guard was
        // held. Neither insertion can observe a competing writer or allocate.
        let _ = self.guard.live.insert(self.key);
        if let Some(route) = self.route.take() {
            let routes = self
                .guard
                .routes
                .as_mut()
                .expect("route storage remains enabled while its shard is locked");
            let _ = routes.insert(self.key, route);
        }
    }
}

impl LocalLivePidKey {
    fn assert_gc_field_contract(&self) {
        let Self { id, serial } = self;
        let _: &u32 = id;
        let _: &u32 = serial;
    }

    fn for_domain(pid: &Pid, domain: &VmIdentityDomain) -> Option<Self> {
        let (id, serial) = pid.local_parts(domain)?;
        Some(Self { id, serial })
    }
}

/// The shared handle every sibling `ProcessTable` holds. Cloning it is a cheap
/// `Arc::clone`; all clones observe one another's writes through the per-shard
/// locks. There is no outer lock: reads and writes go straight to the owning
/// shard's `RwLock`.
pub type SharedLiveSet = Arc<LiveSet>;

/// Create a fresh, empty shared live-pid set.
///
/// `ProcessTable::new` / `with_arc_pid_gen` each call this for a standalone
/// table; `Scheduler::new_sibling` instead clones the primary's handle so all
/// N tables share one node-global live set.
pub fn new_shared(domain: VmIdentityDomain) -> SharedLiveSet {
    Arc::new(LiveSet::new(domain))
}

/// The node-global set of live (created, not-yet-exited) local-node pids,
/// sharded into `NUM_SHARDS` independent stable-key buckets.
pub struct LiveSet {
    publication: ProcessPublication,
}

impl LiveSet {
    /// Compile-time ownership contract for the shared liveness index.
    pub(crate) fn assert_gc_field_contract(&self) {
        let Self { publication } = self;
        let _: &ProcessPublication = publication;
        let _: fn(&ProcessPublication) = ProcessPublication::assert_detached_root_contract;
    }

    /// Create a fresh, empty live-pid set.
    pub fn new(domain: VmIdentityDomain) -> Self {
        Self {
            publication: ProcessPublication::new(domain),
        }
    }

    pub(crate) fn enable_routes(&self) {
        self.publication.enable_routes();
    }

    pub(crate) fn prepare_publication(
        &self,
        pid: &Pid,
        route: Option<DirectoryEntry>,
    ) -> Result<PreparedProcessPublication<'_>, PublicationReservationError> {
        self.publication.prepare_fresh(pid, route)
    }

    pub(crate) fn route(&self, pid: &Pid) -> Option<DirectoryEntry> {
        self.publication.route(pid)
    }

    pub(crate) fn set_route(
        &self,
        pid: &Pid,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), RouteUpdateError> {
        self.publication.set_route(pid, home, producer)
    }

    pub(crate) fn prepare_route_home_update(
        &self,
        pid: &Pid,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, RouteUpdateError> {
        self.publication.prepare_route_home_update(pid, producer)
    }

    pub(crate) fn route_len(&self) -> usize {
        self.publication
            .shards
            .iter()
            .map(|shard| {
                let guard = shard
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.routes.as_deref().map_or(0, HashMap::len)
            })
            .sum()
    }

    /// Record that `pid` now names a live process. Called at spawn, BEFORE any
    /// BEAM code can observe the pid. Locks only `pid`'s shard.
    ///
    /// # Panics
    ///
    /// Panics if `pid` carries local parts from a different VM identity
    /// domain than the one this live set is bound to. Every pid the spawn
    /// path inserts here is minted by this VM, so a foreign-domain pid
    /// indicates a caller bug upstream, not a reachable runtime condition.
    pub fn insert(&self, pid: Pid) {
        self.publication.insert_live(pid);
    }

    /// Record that `pid` has exited. Called from the process-reap paths.
    /// Returns whether the pid was present (test/introspection helper). Locks
    /// only `pid`'s shard.
    pub fn remove(&self, pid: &Pid) -> bool {
        self.publication.remove(pid, true)
    }

    /// Remove a pid during VM halt without dispatching resource callbacks.
    ///
    /// `erlang:halt` bypasses ordinary process-exit signaling. Resource-domain
    /// shutdown subsequently cancels the still-active monitors.
    pub(crate) fn remove_for_vm_halt(&self, pid: &Pid) -> bool {
        self.publication.remove(pid, false)
    }

    /// Whether `pid` names a live process on the node. Locks only `pid`'s shard
    /// (read), so concurrent probes for pids in different shards do not contend.
    pub fn contains(&self, pid: &Pid) -> bool {
        self.publication.contains(pid)
    }

    /// Take a consistent node-wide snapshot of the live pids.
    ///
    /// The read guards are acquired in shard order and held together while the
    /// set is copied. Spawn and exit update one shard at a time, so the result
    /// describes the set at the instant the final guard is acquired, matching
    /// OTP `processes/0`'s consistent-snapshot contract. A process may still
    /// spawn or exit after the copy; node-wide fan-out users such as old-code
    /// scans and `memsup` must tolerate that later lifecycle race. Migration
    /// does not affect membership.
    ///
    /// # Panics
    ///
    /// Panics if [`VmIdentityDomain::mint_pid`] rejects re-minting a stored
    /// key, which happens only when the domain has already been
    /// terminalized at final VM teardown (`VmIdentityError::Terminal`) --
    /// every key stored here was minted successfully by this same domain, so
    /// the pid-number-range check cannot fail. A snapshot taken during
    /// ordinary VM operation, before the owning identity domain's final
    /// handle is dropped, cannot hit this.
    pub fn snapshot(&self) -> Vec<Pid> {
        let guards: Vec<_> = self
            .publication
            .shards
            .iter()
            .map(|shard| {
                shard
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            })
            .collect();
        let mut pids = Vec::with_capacity(guards.iter().map(|shard| shard.live.len()).sum());
        for shard in guards {
            pids.extend(shard.live.iter().map(|key| {
                self.publication
                    .domain
                    .mint_pid(key.id, key.serial)
                    .expect("live-set entries were minted by this VM")
            }));
        }
        pids.sort_by_key(|pid| (pid.id(), pid.serial()));
        pids
    }

    /// Number of live pids tracked (test/introspection helper). Sums across all
    /// shards, locking each read-side in turn.
    pub fn len(&self) -> usize {
        self.publication
            .shards
            .iter()
            .map(|s| {
                s.read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .live
                    .len()
            })
            .sum()
    }

    /// Whether the set holds no live pids.
    pub fn is_empty(&self) -> bool {
        self.publication.shards.iter().all(|s| {
            s.read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .live
                .is_empty()
        })
    }

    #[cfg(test)]
    pub(crate) fn publication_presence(&self, pid: &Pid) -> (bool, bool) {
        self.publication.publication_presence(pid)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_publication_reservation(&self) {
        self.publication
            .fail_next_reservation
            .store(true, std::sync::atomic::Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn poison_publication_shard(&self, pid: &Pid) -> ! {
        let key = self
            .publication
            .local_key(pid)
            .expect("a poison test requires an exact local pid");
        let _guard = self.publication.shards[shard_of_key(key)].write().unwrap();
        panic!("contained panic while holding a process-publication shard");
    }

    #[doc(hidden)]
    /// The shard count (test/introspection helper for the sharding invariant).
    pub const NUM_SHARDS: usize = NUM_SHARDS;
}

impl std::fmt::Debug for LiveSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveSet")
            .field("live", &self.len())
            .field("routes", &self.route_len())
            .field("shards", &NUM_SHARDS)
            .finish()
    }
}

impl dreamvm_resources::NativeResourceProcessLiveness for LiveSet {
    fn is_process_alive(&self, pid: &Pid) -> bool {
        self.contains(pid)
    }

    fn bind_native_resource_domain(&self, domain: Weak<dreamvm_resources::NativeResourceDomain>) {
        let domain = domain
            .upgrade()
            .expect("a VM live set cannot bind a dropped native resource domain");
        if let Err(candidate) = self.publication.native_resource_domain.set(domain) {
            let existing = self
                .publication
                .native_resource_domain
                .get()
                .expect("a successfully bound VM live set must retain its resource domain");
            assert!(
                Arc::ptr_eq(existing, &candidate),
                "one VM live set cannot notify multiple native resource domains"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::{NodeIdentityReservation, NodeName};

    fn pid(domain: &VmIdentityDomain, id: u32, serial: u32) -> Pid {
        domain.mint_pid(id, serial).expect("live test domain")
    }

    /// A contained panic that unwound while holding a shard lock must not make
    /// the live set unusable for every later caller.
    ///
    /// The set is consulted by `is_process_alive`, `processes/0`, and the
    /// resource domain, on every scheduler. Resolving a poisoned shard by
    /// panicking would turn one process-level `rust_panic` into a permanent
    /// VM-wide failure on whichever thread arrived next. The critical sections
    /// are plain set operations, so poison carries no information and recovery
    /// is correct; see the "Mutex poisoning" section of
    /// `docs/stewardship/resilience.md`.
    #[test]
    fn a_poisoned_shard_still_serves_membership() {
        let domain = VmIdentityDomain::new();
        let set = Arc::new(LiveSet::new(domain.clone()));
        set.insert(pid(&domain, 1, 0));

        let poisoner = Arc::clone(&set);
        let target = pid(&domain, 1, 0);
        let panicked =
            std::thread::spawn(move || poisoner.poison_publication_shard(&target)).join();
        assert!(panicked.is_err(), "the helper thread must have panicked");

        assert!(set.contains(&pid(&domain, 1, 0)));
        set.insert(pid(&domain, 2, 0));
        assert_eq!(set.len(), 2);
        assert!(!set.is_empty());
        assert_eq!(set.snapshot().len(), 2);
        assert!(set.remove(&pid(&domain, 1, 0)));
        assert_eq!(set.len(), 1);
    }

    #[test]
    fn membership_snapshot_and_shards_track_exact_local_pids() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        for id in 1..=100 {
            set.insert(pid(&domain, id, 0));
        }
        assert_eq!(set.len(), 100);
        let expected: HashSet<_> = (1..=100)
            .map(|id| LocalLivePidKey { id, serial: 0 })
            .collect();
        let actual: HashSet<_> = set
            .snapshot()
            .into_iter()
            .map(|pid| {
                LocalLivePidKey::for_domain(&pid, &domain)
                    .expect("snapshot pids retain the live-set domain")
            })
            .collect();
        assert_eq!(actual, expected);
        for shard in &set.publication.shards {
            assert!(!shard.read().unwrap().live.is_empty());
        }
        for id in 1..=100 {
            assert!(set.remove(&pid(&domain, id, 0)));
        }
        assert!(set.is_empty());
    }

    #[test]
    fn stale_serial_and_foreign_provenance_do_not_match() {
        let domain = VmIdentityDomain::new();
        let foreign_domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let live = pid(&domain, 1, 0);
        set.insert(live.clone());

        assert!(!set.contains(&pid(&domain, 1, 7)));
        assert!(!set.contains(&pid(&foreign_domain, 1, 0)));
        assert!(!set.contains(&Pid::external(live.to_erly())));
        assert!(set.contains(&live));
    }

    #[test]
    fn membership_survives_activation_stop_and_restart() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let process = pid(&domain, 41, 2);
        set.insert(process.clone());

        let first_token = domain.begin_distribution_incarnation().unwrap();
        let mut first =
            NodeIdentityReservation::exact(NodeName::parse("first@live.test").unwrap(), 7).unwrap();
        domain
            .activate_distribution(&first_token, &mut first)
            .unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);

        domain.finish_distribution_stop(first_token).unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);

        let second_token = domain.begin_distribution_incarnation().unwrap();
        let mut second =
            NodeIdentityReservation::exact(NodeName::parse("second@live.test").unwrap(), 8)
                .unwrap();
        domain
            .activate_distribution(&second_token, &mut second)
            .unwrap();
        assert!(set.contains(&process));
        assert_eq!(set.snapshot(), vec![process.clone()]);
        assert!(set.remove(&process));
        domain.finish_distribution_stop(second_token).unwrap();
    }

    #[test]
    fn concurrent_contains_and_remove_stay_defined() {
        let domain = VmIdentityDomain::new();
        let set = Arc::new(LiveSet::new(domain.clone()));
        let target = pid(&domain, 1, 0);
        set.insert(target.clone());
        let barrier = Arc::new(std::sync::Barrier::new(9));
        let readers: Vec<_> = (0..8)
            .map(|_| {
                let set = Arc::clone(&set);
                let barrier = Arc::clone(&barrier);
                let target = target.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..20_000 {
                        std::hint::black_box(set.contains(&target));
                    }
                })
            })
            .collect();
        barrier.wait();
        set.remove(&target);
        for reader in readers {
            reader.join().unwrap();
        }
        assert!(!set.contains(&target));
    }

    #[test]
    fn single_scheduler_publication_allocates_no_routes() {
        let domain = VmIdentityDomain::new();
        let set = LiveSet::new(domain.clone());
        let target = pid(&domain, 1, 0);

        set.prepare_publication(&target, None)
            .expect("single-scheduler membership reservation")
            .publish();

        assert!(set.contains(&target));
        assert_eq!(set.publication_presence(&target), (true, false));
        assert_eq!(set.route_len(), 0);
        assert!(set.publication.shards.iter().all(|shard| {
            shard
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .routes
                .is_none()
        }));
    }
}
