//! Cross-scheduler process-addressing diagnostics.
//!
//! Production delivery resolves and pins the exact generation through
//! [`crate::PidDirectory`]. [`InboxDirectory`] is the read-only assembly and
//! diagnostic facade over the same sixteen publication shards as
//! [`crate::LiveSet`], so fresh publication and close change route and liveness
//! under one exact-PID lock. Migration changes the home only after validating
//! the stable producer under that same lock.
//!
//! A single-scheduler VM does not construct this facade. Its shared directory
//! cells therefore retain no producer routes.

use std::sync::Arc;

#[cfg(test)]
use dreamvm_term::Pid;

use crate::inbox::InboxProducer;
use crate::live_set::SharedLiveSet;

/// The read-only cross-scheduler route view for one VM publication domain.
///
/// The joined [`crate::PidDirectory`] constructs this facade from its existing
/// live-set handle. The facade is read-only: lifecycle and route transitions
/// remain operations on the joined authority.
pub struct InboxDirectory {
    live_set: SharedLiveSet,
}

impl InboxDirectory {
    /// Construct the read facade after its joined PID directory enables routes.
    pub(crate) fn new(live_set: SharedLiveSet) -> Self {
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

    /// Test-only projection for legacy facade assertions. Production delivery
    /// resolves an exact pinned route through `PidDirectory`.
    #[cfg(test)]
    pub(crate) fn get(&self, pid: &Pid) -> Option<(usize, Arc<InboxProducer>)> {
        let route = self.live_set.resolve_route(pid).ok()?;
        let home = match route.phase {
            crate::live_set::ResolvedRoutePhase::PendingSpawn { home }
            | crate::live_set::ResolvedRoutePhase::Active { home }
            | crate::live_set::ResolvedRoutePhase::Moving { source: home, .. } => home,
        };
        Some((usize::from(home), Arc::clone(route.producer())))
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
    use crate::live_set::{PublicationPhase, PublicationReservationError, new_shared};
    use dreamvm_term::{Term, VmIdentityDomain};

    fn pid(domain: &VmIdentityDomain, n: u32) -> Pid {
        domain.mint_pid(n, 0).expect("valid local test pid")
    }

    fn publication_views(domain: &VmIdentityDomain) -> (SharedLiveSet, Arc<InboxDirectory>) {
        let live_set = new_shared(domain.clone());
        live_set.enable_routes();
        let directory = Arc::new(InboxDirectory::new(Arc::clone(&live_set)));
        (live_set, directory)
    }

    fn publish(live_set: &SharedLiveSet, target: &Pid, home: usize, producer: Arc<InboxProducer>) {
        live_set
            .prepare_publication(target, Some((home, producer)), PublicationPhase::Active)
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
        let generation = live_set.generation(&target).expect("published generation");
        live_set
            .prepare_route_home_update(&target, generation, &producer)
            .expect("route update recovers the poisoned shard")
            .publish(1);
        assert_eq!(directory.get(&target).map(|(home, _)| home), Some(1));
        assert!(live_set.remove(&target));
        assert_eq!(live_set.publication_presence(&target), (false, false));
    }

    #[test]
    fn failed_reservation_publishes_neither_half() {
        let domain = VmIdentityDomain::new();
        let (live_set, directory) = publication_views(&domain);
        let target = pid(&domain, 11);
        live_set.fail_next_publication_reservation();

        let result = live_set.prepare_publication(
            &target,
            Some((0, crate::inbox::Inbox::new().producer())),
            PublicationPhase::Active,
        );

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
            .prepare_publication(
                &target,
                Some((0, crate::inbox::Inbox::new().producer())),
                PublicationPhase::Active,
            )
            .expect("reservation succeeds");
        drop(prepared);

        assert_eq!(live_set.publication_presence(&target), (false, false));
        assert!(directory.is_empty());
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

        let generation = live_set.generation(&target).expect("published generation");
        live_set
            .prepare_route_home_update(&target, generation, &producer)
            .expect("migration retains the stable producer")
            .publish(3);
        assert_eq!(observer.get(&target).map(|(home, _)| home), Some(3));
        assert_eq!(directory.len(), 1, "migration does not add a route");

        let stale = crate::inbox::Inbox::new().producer();
        assert!(matches!(
            live_set.prepare_route_home_update(&target, generation, &stale),
            Err(crate::live_set::RouteUpdateError::StaleProducer)
        ));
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

        assert!(live_set.remove(&target));
        assert_eq!(live_set.publication_presence(&target), (false, false));
        assert!(live_set.is_empty());
        assert!(directory.is_empty());
        assert!(!live_set.remove(&target));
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
        let (live_set, _directory) = publication_views(&domain);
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
            assert!(live_set.remove(&target));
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
