//! Cross-scheduler process addressing.
//!
//! Each live process in a multi-scheduler VM publishes its owning scheduler
//! and cloneable [`InboxProducer`] through this facade. [`InboxDirectory`] and
//! [`crate::LiveSet`] share the same sixteen publication shards, so fresh
//! publication and close change route and liveness under one exact-pid lock.
//! Migration changes the home only after validating the stable producer under
//! that same lock.
//!
//! A single-scheduler VM does not construct this facade. Its shared live set
//! therefore allocates neither route maps nor producer entries.

use std::sync::Arc;

use dreamvm_term::Pid;

use crate::inbox::InboxProducer;
use crate::live_set::{PreparedRouteHomeUpdate, RouteUpdateError, SharedLiveSet};

/// Failure to seed or update a cross-scheduler process route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxDirectoryUpdateError {
    /// The exact local pid has no live membership in this publication domain.
    NotLive,
    /// A migration update found no existing route for the live pid.
    MissingRoute,
    /// The update supplied a different producer from the migration-stable one.
    StaleProducer,
    /// Route storage was not enabled for this publication domain.
    RoutesDisabled,
    /// The route map could not reserve space for a new entry.
    Capacity,
}

impl std::fmt::Display for InboxDirectoryUpdateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let message = match self {
            Self::NotLive => "the pid is not live in this publication domain",
            Self::MissingRoute => "the live pid has no cross-scheduler route",
            Self::StaleProducer => "the route update supplied a stale inbox producer",
            Self::RoutesDisabled => "cross-scheduler routes are disabled",
            Self::Capacity => "the route map could not reserve an entry",
        };
        f.write_str(message)
    }
}

impl std::error::Error for InboxDirectoryUpdateError {}

impl From<RouteUpdateError> for InboxDirectoryUpdateError {
    fn from(value: RouteUpdateError) -> Self {
        match value {
            RouteUpdateError::NotLive => Self::NotLive,
            RouteUpdateError::MissingRoute => Self::MissingRoute,
            RouteUpdateError::StaleProducer => Self::StaleProducer,
            RouteUpdateError::RoutesDisabled => Self::RoutesDisabled,
            RouteUpdateError::Capacity => Self::Capacity,
        }
    }
}

/// The cross-scheduler routing facade for one VM publication domain.
///
/// Construction takes the VM's existing live-set handle rather than a bare
/// identity domain. That makes it impossible for scheduler assembly to create
/// an independently locked route mirror for the same pids.
pub struct InboxDirectory {
    live_set: SharedLiveSet,
}

impl InboxDirectory {
    /// Enable and expose routes on the supplied VM-shared live set.
    pub fn new(live_set: SharedLiveSet) -> Self {
        live_set.enable_routes();
        Self { live_set }
    }

    /// Compile-time ownership contract for cross-scheduler inbox addressing.
    pub(crate) fn assert_detached_root_contract(&self) {
        let Self { live_set } = self;
        let _: &SharedLiveSet = live_set;
        let _: fn(&crate::live_set::LiveSet) = crate::live_set::LiveSet::assert_gc_field_contract;
        let _: fn(&InboxProducer) = InboxProducer::assert_detached_root_contract;
    }

    pub(crate) fn shares_live_set(&self, live_set: &SharedLiveSet) -> bool {
        Arc::ptr_eq(&self.live_set, live_set)
    }

    /// `true` when the aggregate route count is zero.
    ///
    /// This count is diagnostic. Lookup always consults the exact shard and
    /// never treats the count as a publication barrier.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live_set.route_len() == 0
    }

    /// Total live producer routes (diagnostics and tests).
    pub fn len(&self) -> usize {
        self.live_set.route_len()
    }

    /// Return the receiver's `(home, producer)`, if the exact pid is live and
    /// cross-scheduler reachable.
    ///
    /// The producer is cloned while holding the pid's shared publication shard
    /// and returned after releasing it. Fresh publication and close update
    /// membership and this route under that same lock.
    #[inline]
    pub fn get(&self, pid: &Pid) -> Option<(usize, Arc<InboxProducer>)> {
        self.live_set.route(pid)
    }

    /// Seed a route for an already-live process or refresh its home.
    ///
    /// Scheduler-set assembly uses the insertion form for processes created
    /// before cross-scheduler wiring. A later update is accepted only for the
    /// same migration-stable producer. Fresh runtime spawn uses the prepared
    /// joint publication transaction instead of this method.
    ///
    /// # Errors
    ///
    /// Returns [`InboxDirectoryUpdateError`] when the pid is not live, route
    /// storage is disabled, a prior route has a different producer, or the
    /// route map cannot reserve capacity.
    pub fn set(
        &self,
        pid: &Pid,
        home: usize,
        producer: Arc<InboxProducer>,
    ) -> Result<(), InboxDirectoryUpdateError> {
        self.live_set
            .set_route(pid, home, producer)
            .map_err(Into::into)
    }

    /// Update a migrated process's home without admitting a missing route.
    #[cfg(test)]
    pub(crate) fn update_home(
        &self,
        pid: &Pid,
        home: usize,
        producer: &Arc<InboxProducer>,
    ) -> Result<(), InboxDirectoryUpdateError> {
        self.live_set
            .prepare_route_home_update(pid, producer)
            .map_err(InboxDirectoryUpdateError::from)?
            .publish(home);
        Ok(())
    }

    pub(crate) fn prepare_home_update(
        &self,
        pid: &Pid,
        producer: &Arc<InboxProducer>,
    ) -> Result<PreparedRouteHomeUpdate<'_>, InboxDirectoryUpdateError> {
        self.live_set
            .prepare_route_home_update(pid, producer)
            .map_err(Into::into)
    }

    /// Remove live membership and the optional route as one shard transition.
    ///
    /// Process exit normally enters through [`crate::LiveSet::remove`] while
    /// holding the alias-registry lifecycle lock. This facade retains the same
    /// complete removal operation for direct directory users and tests.
    pub fn remove(&self, pid: &Pid) -> bool {
        self.live_set.remove(pid)
    }
}

impl std::fmt::Debug for InboxDirectory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxDirectory")
            .field("entries", &self.len())
            .field("shards", &crate::LiveSet::NUM_SHARDS)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live_set::{PublicationReservationError, new_shared};
    use dreamvm_term::{Term, VmIdentityDomain};

    fn pid(domain: &VmIdentityDomain, n: u32) -> Pid {
        domain.mint_pid(n, 0).expect("valid local test pid")
    }

    fn publication_views(domain: &VmIdentityDomain) -> (SharedLiveSet, Arc<InboxDirectory>) {
        let live_set = new_shared(domain.clone());
        let directory = Arc::new(InboxDirectory::new(Arc::clone(&live_set)));
        (live_set, directory)
    }

    fn publish(live_set: &SharedLiveSet, target: &Pid, home: usize, producer: Arc<InboxProducer>) {
        live_set
            .prepare_publication(target, Some((home, producer)))
            .expect("fresh publication reserves both entries")
            .publish();
    }

    #[test]
    fn prepared_publication_is_visible_through_both_facades() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 7);
        let inbox = crate::inbox::Inbox::new();
        let producer = inbox.producer();

        publish(&live_set, &target, 2, Arc::clone(&producer));

        assert!(live_set.contains(&target));
        assert_eq!(live_set.publication_presence(&target), (true, true));
        assert_eq!(directory.len(), 1);
        let (home, found) = directory.get(&target).expect("route published");
        assert_eq!(home, 2);
        assert!(Arc::ptr_eq(&found, &producer));
    }

    #[test]
    fn a_poisoned_publication_shard_still_serves_both_facades() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 8);
        let producer = crate::inbox::Inbox::new().producer();
        publish(&live_set, &target, 0, Arc::clone(&producer));

        let poisoner = Arc::clone(&live_set);
        let poisoned = target.clone();
        let panicked =
            std::thread::spawn(move || poisoner.poison_publication_shard(&poisoned)).join();
        assert!(panicked.is_err(), "the helper thread must have panicked");

        assert!(live_set.contains(&target));
        directory
            .update_home(&target, 1, &producer)
            .expect("route update recovers the poisoned shard");
        assert_eq!(directory.get(&target).map(|(home, _)| home), Some(1));
        assert!(directory.remove(&target));
        assert_eq!(live_set.publication_presence(&target), (false, false));
    }

    #[test]
    fn failed_reservation_publishes_neither_half() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 11);
        live_set.fail_next_publication_reservation();

        let result =
            live_set.prepare_publication(&target, Some((0, crate::inbox::Inbox::new().producer())));

        assert!(matches!(result, Err(PublicationReservationError::Capacity)));
        assert_eq!(live_set.publication_presence(&target), (false, false));
        assert_eq!(live_set.len(), 0);
        assert_eq!(directory.len(), 0);
    }

    #[test]
    fn dropping_a_prepared_publication_publishes_nothing() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 12);
        let prepared = live_set
            .prepare_publication(&target, Some((0, crate::inbox::Inbox::new().producer())))
            .expect("reservation succeeds");
        drop(prepared);

        assert_eq!(live_set.publication_presence(&target), (false, false));
        assert!(directory.is_empty());
    }

    #[test]
    fn scheduler_seed_requires_live_membership() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 3);
        let producer = crate::inbox::Inbox::new().producer();

        assert_eq!(
            directory.set(&target, 0, Arc::clone(&producer)),
            Err(InboxDirectoryUpdateError::NotLive)
        );
        live_set.insert(target.clone());
        directory
            .set(&target, 0, Arc::clone(&producer))
            .expect("assembly seeds an already-live process");
        assert_eq!(live_set.publication_presence(&target), (true, true));
    }

    #[test]
    fn migration_updates_home_and_rejects_a_stale_producer() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let observer = InboxDirectory::new(Arc::clone(&live_set));
        let target = pid(&domain, 5);
        let inbox = crate::inbox::Inbox::new();
        let producer = inbox.producer();
        publish(&live_set, &target, 0, Arc::clone(&producer));

        directory
            .update_home(&target, 3, &producer)
            .expect("migration retains the stable producer");
        assert_eq!(observer.get(&target).map(|(home, _)| home), Some(3));
        assert_eq!(directory.len(), 1, "migration does not add a route");

        let stale = crate::inbox::Inbox::new().producer();
        assert_eq!(
            directory.update_home(&target, 1, &stale),
            Err(InboxDirectoryUpdateError::StaleProducer)
        );
        let (home, found) = directory.get(&target).expect("old route retained");
        assert_eq!(home, 3);
        assert!(Arc::ptr_eq(&found, &producer));
    }

    #[test]
    fn close_removes_membership_and_route_together() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 9);
        publish(&live_set, &target, 1, crate::inbox::Inbox::new().producer());

        assert!(directory.remove(&target));
        assert_eq!(live_set.publication_presence(&target), (false, false));
        assert!(live_set.is_empty());
        assert!(directory.is_empty());
        assert!(!directory.remove(&target));
    }

    #[test]
    fn cross_scheduler_facade_observes_publication_from_another_thread() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory_a) = publication_views(&domain);
        let directory_b = Arc::new(InboxDirectory::new(Arc::clone(&live_set)));
        let target = pid(&domain, 17);
        let producer = crate::inbox::Inbox::new().producer();
        let start = Arc::new(std::sync::Barrier::new(2));
        let published = Arc::new(std::sync::Barrier::new(2));

        let writer_live = Arc::clone(&live_set);
        let writer_target = target.clone();
        let writer_producer = Arc::clone(&producer);
        let writer_start = Arc::clone(&start);
        let writer_published = Arc::clone(&published);
        let writer = std::thread::spawn(move || {
            writer_start.wait();
            publish(&writer_live, &writer_target, 4, writer_producer);
            writer_published.wait();
        });

        start.wait();
        published.wait();
        let (home, found) = directory_b.get(&target).expect("sibling route visible");
        assert_eq!(home, 4);
        assert!(Arc::ptr_eq(&found, &producer));
        assert!(directory_a.shares_live_set(&live_set));
        writer.join().unwrap();
    }

    #[test]
    fn concurrent_readers_observe_no_half_visible_transition() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 21);
        let producer = crate::inbox::Inbox::new().producer();
        let barrier = Arc::new(std::sync::Barrier::new(5));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let live_set = Arc::clone(&live_set);
                let target = target.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    for _ in 0..10_000 {
                        let (live, routed) = live_set.publication_presence(&target);
                        assert_eq!(live, routed, "one shard read cannot see half state");
                    }
                })
            })
            .collect();

        barrier.wait();
        for _ in 0..2_000 {
            publish(&live_set, &target, 0, Arc::clone(&producer));
            assert!(directory.remove(&target));
        }
        for reader in readers {
            reader.join().unwrap();
        }
        assert_eq!(live_set.publication_presence(&target), (false, false));
    }

    #[test]
    fn exact_current_source_erased_pid_uses_the_same_route() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let internal = pid(&domain, 25);
        publish(
            &live_set,
            &internal,
            2,
            crate::inbox::Inbox::new().producer(),
        );

        let source_erased = domain
            .classify_pid(internal.to_erly(), None)
            .expect("exact-current source-erased pid");
        assert_eq!(directory.get(&source_erased).map(|(home, _)| home), Some(2));
    }

    #[test]
    fn fetched_producer_stages_into_the_owning_inbox() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 31);
        let mut inbox = crate::inbox::Inbox::new();
        let producer = inbox.producer();
        publish(&live_set, &target, 0, producer);

        directory
            .get(&target)
            .expect("route exists")
            .1
            .stage_message(Term::int(42), None);
        inbox.ingest();
        assert_eq!(inbox.message_len(), 1);
    }
}
