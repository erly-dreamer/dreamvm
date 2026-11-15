//! Per-VM table authority over immutable resident-term Store versions.

use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_process::{
    RuntimeLiteralPublisherGuard, RuntimeLiteralReleaseKind, RuntimeLiteralReleaseQueue,
    RuntimeLiteralReleaseReservation,
};
use dreamvm_term::{
    FragmentVmDomain, OwnedTerm, OwnedTermCohort, ResidentPersistentTermCohortMutationFailure,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermLookupFailure, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermRejection, ResidentPersistentTermRelease, ResidentPersistentTermSnapshot,
    ResidentPersistentTermStoreVersion, VmIdentityDomain,
};

/// Outcome of one `persistent_term:put_new/2` transaction.
pub use dreamvm_term::ResidentPersistentTermPutNewOutcome as ResidentPutNewOutcome;

#[cfg(test)]
std::thread_local! {
    static REFUSE_RELEASE_RESERVATION: std::cell::Cell<bool> = const {
        std::cell::Cell::new(false)
    };
}

/// Per-VM persistent-term owner.
///
/// One exclusive lock serializes the current-version key hash and semantic
/// comparison, immutable replacement preparation, and publication. The final
/// assignment swaps an allocation-complete version and performs no further
/// semantic work. Readers may clone a version in constant time and release the
/// lock before snapshot traversal or process import.
pub struct PersistentTermTable {
    vm: VmIdentityDomain,
    current: RwLock<PersistentTermState>,
}

struct PersistentTermState {
    version: ResidentPersistentTermStoreVersion,
    publishers: Vec<RuntimeLiteralPublisherGuard>,
    release_queue: Option<std::sync::Arc<RuntimeLiteralReleaseQueue>>,
    runtime_attached: bool,
}

impl PersistentTermState {
    fn reserve_release(&mut self) -> Result<Option<RuntimeLiteralReleaseReservation>, ()> {
        if !self.runtime_attached {
            return Ok(None);
        }
        #[cfg(test)]
        if REFUSE_RELEASE_RESERVATION.with(|refuse| refuse.replace(false)) {
            return Err(());
        }
        self.publishers.try_reserve(1).map_err(|_| ())?;
        self.release_queue
            .as_ref()
            .expect("an attached table retains the shared release queue")
            .reserve_slot()
            .map(Some)
            .map_err(|_| ())
    }

    fn publish(
        &mut self,
        replacement: ResidentPersistentTermStoreVersion,
        release: Option<ResidentPersistentTermRelease>,
        candidate_area: Option<dreamvm_term::ResidentLiteralArea>,
        reservation: Option<RuntimeLiteralReleaseReservation>,
    ) -> RetiredPublication {
        if let Some(release) = release.as_ref() {
            release.retire();
        }
        let previous = std::mem::replace(&mut self.version, replacement);
        let withdrawn_publisher = release.as_ref().and_then(|release| {
            let area = release.area()?;
            let index = self
                .publishers
                .iter()
                .position(|publisher| publisher.area().same_source(area));
            match index {
                Some(index) => Some(self.publishers.swap_remove(index)),
                None if self.runtime_attached => {
                    panic!("every borrowable persistent binding retains its publisher")
                }
                None => None,
            }
        });
        let candidate_publisher = match (candidate_area, reservation) {
            (Some(area), Some(reservation)) => {
                Some(reservation.publish(area, RuntimeLiteralReleaseKind::PersistentTerm))
            }
            (Some(area), None) => {
                area.close_admission();
                None
            }
            (None, Some(reservation)) => {
                drop(reservation);
                None
            }
            (None, None) => None,
        };
        if let Some(publisher) = candidate_publisher {
            self.publishers.push(publisher);
            self.publishers
                .last_mut()
                .expect("the just-published source is retained")
                .publish();
        }
        RetiredPublication {
            previous,
            release,
            withdrawn_publisher,
        }
    }
}

// The previous Store also retains compound keys whose value is immediate.
// Its canonical consuming visitor retires each root independently off-loan.
struct RetiredPublication {
    previous: ResidentPersistentTermStoreVersion,
    release: Option<ResidentPersistentTermRelease>,
    withdrawn_publisher: Option<RuntimeLiteralPublisherGuard>,
}

fn retire_publication(
    retired: Option<RetiredPublication>,
    unused: impl IntoIterator<Item = OwnedTerm>,
) -> std::thread::Result<()> {
    let (previous, release, publisher) = retired.map_or((None, None, None), |retired| {
        (
            Some(retired.previous),
            retired.release,
            retired.withdrawn_publisher,
        )
    });
    drop(publisher);
    let roots = release
        .into_iter()
        .flat_map(|source| {
            let (key, value) = source.into_original_roots();
            [key, value]
        })
        .chain(unused);
    let incident = retire_owned_roots(roots);
    drop(previous);
    incident
}

fn retire_release_roots(
    releases: impl IntoIterator<Item = ResidentPersistentTermRelease>,
) -> std::thread::Result<()> {
    retire_owned_roots(releases.into_iter().flat_map(|source| {
        let (key, value) = source.into_original_roots();
        [key, value]
    }))
}

fn retire_owned_roots(roots: impl IntoIterator<Item = OwnedTerm>) -> std::thread::Result<()> {
    let mut first = None;
    for root in roots {
        if let Err(incident) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(root)))
        {
            if first.is_none() {
                first = Some(incident);
            } else if let Err(nested) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
            {
                std::mem::forget(nested);
            }
        }
    }
    first.map_or(Ok(()), Err)
}

impl PersistentTermTable {
    /// Create an empty standalone table with its VM's publication capability.
    ///
    /// Removed bindings retire immediately outside the table lock. A table
    /// without an attached VM has no process fanout owner to retain them.
    #[must_use]
    pub fn new_in_domain(publication: FragmentVmDomain) -> Self {
        Self::new(publication, None)
    }

    /// Create the table attached to one actual scheduler environment.
    /// Its last scheduler owner must finish the retained release queue.
    #[must_use]
    #[doc(hidden)]
    pub fn new_runtime_in_domain(
        publication: FragmentVmDomain,
        release_queue: std::sync::Arc<RuntimeLiteralReleaseQueue>,
    ) -> Self {
        Self::new(publication, Some(release_queue))
    }

    fn new(
        publication: FragmentVmDomain,
        release_queue: Option<std::sync::Arc<RuntimeLiteralReleaseQueue>>,
    ) -> Self {
        let vm = publication.vm_identity_domain();
        let runtime_attached = release_queue.is_some();
        Self {
            current: RwLock::new(PersistentTermState {
                version: ResidentPersistentTermStoreVersion::new(publication),
                publishers: Vec::new(),
                release_queue,
                runtime_attached,
            }),
            vm,
        }
    }

    /// Retire remaining fanout sources after the actual runtime owner drains.
    ///
    /// The caller proves every scheduler's process graph and ingress terminal.
    /// Retained Rust table handles become standalone; their snapshots and
    /// lookup results remain valid physical source owners. No Arc count decides
    /// this transition. All source destruction runs after the table loan ends.
    ///
    /// # Errors
    ///
    /// Returns the first contained destructor incident after attempting every
    /// original key and value independently.
    #[doc(hidden)]
    pub fn close_runtime_publishers(&self) -> std::thread::Result<()> {
        let publishers = {
            let mut current = self.write();
            current.runtime_attached = false;
            std::mem::take(&mut current.publishers)
        };
        let mut first = None;
        for publisher in publishers {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(publisher)))
            {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(nested) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(nested);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// Finish shared retirement after code publishers, heaps, and ingress close.
    #[doc(hidden)]
    pub fn finish_runtime_releases(&self) -> std::thread::Result<()> {
        self.close_runtime_publishers()?;
        let queue = self.read().release_queue.clone();
        if let Some(queue) = queue {
            queue.finish_after_runtime_close()
        } else {
            Ok(())
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, PersistentTermState> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, PersistentTermState> {
        self.current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Borrow the exact VM identity domain owned by this table.
    #[must_use]
    pub fn vm_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    /// Clone the immutable current version under the publication lock.
    pub fn snapshot_version(&self) -> ResidentPersistentTermStoreVersion {
        self.read().version.clone()
    }

    /// Retain one coherent current version for bounded physical traversal.
    pub fn begin_snapshot(&self) -> ResidentPersistentTermSnapshot {
        self.snapshot_version().begin_snapshot()
    }

    /// Retain one coherent current version for bounded `info/0` measurement.
    pub fn begin_info(&self) -> ResidentPersistentTermInfoCursor {
        self.snapshot_version().begin_info()
    }

    /// Look up one independently owned key in one coherent current version.
    ///
    /// Capturing the version under the read lock is the lookup's linearization
    /// point. Key traversal and retirement occur after that lock is released.
    ///
    /// # Errors
    ///
    /// Returns the original key with its semantic or projection rejection.
    pub fn lookup(
        &self,
        key: OwnedTerm,
    ) -> Result<Option<OwnedTerm>, ResidentPersistentTermLookupFailure> {
        self.snapshot_version().lookup(key)
    }

    /// Borrow candidates in one coherent current version under an exact key
    /// hash without cloning per-entry `Arc` roots or allocating `OwnedTerm`.
    ///
    /// # Errors
    /// Returns a typed rejection if HAMT navigation fails.
    #[doc(hidden)]
    pub fn with_borrowed_candidates<R>(
        &self,
        exact_hash: u64,
        visit: impl FnOnce(dreamvm_term::ResidentPersistentTermBorrowedCandidates<'_>) -> R,
    ) -> Result<R, ResidentPersistentTermRejection> {
        self.snapshot_version()
            .with_borrowed_candidates(exact_hash, visit)
    }

    /// Atomically install one key-value pair unless the value is exactly equal.
    ///
    /// An exactly equal candidate preserves the original immutable entry.
    ///
    /// # Errors
    ///
    /// Returns the original key and value if replacement preparation fails.
    /// The current version remains unchanged.
    pub fn put(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<(), ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => {
                return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                    key, value,
                ));
            }
        };
        let mut mutation = current.version.put(key, value)?;
        let candidate_area = mutation.candidate_literal_area().cloned();
        let unused = mutation.take_unused_inputs();
        let (replacement, release) = mutation.into_parts();
        let retired = replacement
            .map(|replacement| current.publish(replacement, release, candidate_area, reservation));
        drop(current);
        retire_publication(retired, unused)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(())
    }

    /// Atomically install one key-value cohort unless the value is exactly equal.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. The
    /// roles may share one qualified Fragment backing because this
    /// persistent-term entry retains them as one lifetime unit. This does not
    /// relax the independent-owner contract of ordinary Store mutation. An
    /// exactly equal candidate preserves the original immutable entry.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when validation, semantic work, or replacement preparation
    /// fails. The current Store version remains unchanged.
    pub fn put_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<(), ResidentPersistentTermCohortMutationFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => {
                return Err(
                    ResidentPersistentTermCohortMutationFailure::allocation_refused(cohort),
                );
            }
        };
        let mut mutation = current.version.put_cohort(cohort)?;
        let candidate_area = mutation.candidate_literal_area().cloned();
        let unused = mutation.take_unused_inputs();
        let (replacement, release) = mutation.into_parts();
        let retired = replacement
            .map(|replacement| current.publish(replacement, release, candidate_area, reservation));
        drop(current);
        retire_publication(retired, unused)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(())
    }

    /// Atomically publish `key -> value` only when the current value is not
    /// exactly equal to the candidate value.
    ///
    /// Returns `true` after publishing an insertion or replacement and
    /// `false` when the current immutable Store version already contains the
    /// exact value. A failure returns both candidate owners and leaves the
    /// current version unchanged. The exclusive lock covers comparison,
    /// replacement preparation, and publication; no semantic work follows the
    /// final version assignment.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermMutationFailure`] when comparison or
    /// preparation cannot complete. The failure owns the unchanged candidate
    /// key and value.
    ///
    /// # Panics
    ///
    /// Panics if a successful mutation has no replacement version, violating
    /// the Store mutation invariant.
    pub fn put_if_changed(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<bool, ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => {
                return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                    key, value,
                ));
            }
        };
        let mut mutation = current.version.put_if_changed(key, value)?;
        let changed = match mutation.outcome() {
            ResidentPutNewOutcome::Inserted => true,
            ResidentPutNewOutcome::AlreadyPresentSame => false,
            ResidentPutNewOutcome::AlreadyPresentDifferent => {
                unreachable!("put_if_changed replaces every different value")
            }
        };
        let candidate_area = mutation.candidate_literal_area().cloned();
        let unused = mutation.take_unused_inputs();
        let (replacement, release) = mutation.into_parts();
        let retired = replacement
            .map(|replacement| current.publish(replacement, release, candidate_area, reservation));
        drop(current);
        retire_publication(retired, unused)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(changed)
    }

    /// Atomically install an absent key or compare its existing value exactly.
    ///
    /// # Errors
    ///
    /// Returns the original key and value if comparison or preparation fails.
    /// The current version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if an inserted entry has no replacement version, violating the
    /// Store mutation invariant.
    pub fn put_new(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<ResidentPutNewOutcome, ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => {
                return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                    key, value,
                ));
            }
        };
        let mut mutation = current.version.put_new(key, value)?;
        let outcome = mutation.outcome();
        let candidate_area = mutation.candidate_literal_area().cloned();
        let unused = mutation.take_unused_inputs();
        let (replacement, release) = mutation.into_parts();
        let retired = replacement
            .map(|replacement| current.publish(replacement, release, candidate_area, reservation));
        drop(current);
        retire_publication(retired, unused)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(outcome)
    }

    /// Atomically install an absent key-value cohort or compare its existing
    /// value exactly.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. A
    /// shared qualified Fragment backing is retained as one persistent-term
    /// lifetime unit. An exactly equal existing value returns
    /// [`ResidentPutNewOutcome::AlreadyPresentSame`]; a different value returns
    /// [`ResidentPutNewOutcome::AlreadyPresentDifferent`] without publication.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when validation, semantic work, or insertion preparation fails.
    /// The current Store version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if a successful mutation has no replacement version, violating
    /// the Store mutation invariant.
    pub fn put_new_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<ResidentPutNewOutcome, ResidentPersistentTermCohortMutationFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => {
                return Err(
                    ResidentPersistentTermCohortMutationFailure::allocation_refused(cohort),
                );
            }
        };
        let mut mutation = current.version.put_new_cohort(cohort)?;
        let outcome = mutation.outcome();
        let candidate_area = mutation.candidate_literal_area().cloned();
        let unused = mutation.take_unused_inputs();
        let (replacement, release) = mutation.into_parts();
        let retired = replacement
            .map(|replacement| current.publish(replacement, release, candidate_area, reservation));
        drop(current);
        retire_publication(retired, unused)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(outcome)
    }

    /// Atomically erase one exact key.
    ///
    /// # Errors
    ///
    /// Returns the original key if comparison or replacement preparation fails.
    /// The current version remains unchanged.
    pub fn erase(&self, key: OwnedTerm) -> Result<bool, ResidentPersistentTermEraseFailure> {
        let mut current = self.write();
        let reservation = match current.reserve_release() {
            Ok(reservation) => reservation,
            Err(()) => return Err(ResidentPersistentTermEraseFailure::allocation_refused(key)),
        };
        let mut erased = current.version.erase(key)?;
        let unused_key = erased.take_unused_key();
        let removed = erased.removed();
        let (replacement, release) = erased.into_parts();
        drop(reservation);
        let retired = current.publish(replacement, release, None, None);
        drop(current);
        retire_publication(Some(retired), unused_key)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(removed)
    }

    /// Atomically replace the current table with one empty same-VM version.
    ///
    /// # Errors
    ///
    /// Returns a storage rejection before publication or binding retirement.
    pub fn erase_all(&self) -> Result<(), ResidentPersistentTermRejection> {
        let mut current = self.write();
        let releases = current.version.prepare_all_releases()?;
        for release in &releases {
            release.retire();
        }
        let empty = current.version.empty_version();
        let previous = std::mem::replace(&mut current.version, empty);
        let publishers = std::mem::take(&mut current.publishers);
        drop(current);
        let incident = retire_release_roots(releases);
        drop(publishers);
        drop(previous);
        incident.unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(())
    }

    /// Clone one coherent current snapshot without retaining the table lock.
    ///
    /// # Errors
    ///
    /// Returns a rejection if projecting or reserving the owned rows fails.
    pub fn snapshot(&self) -> Result<Vec<(OwnedTerm, OwnedTerm)>, ResidentPersistentTermRejection> {
        self.snapshot_version().snapshot()
    }

    /// Return the exact current entry count and known retained byte estimate.
    ///
    /// # Errors
    ///
    /// Returns a rejection if measuring the retained graph fails.
    pub fn info(&self) -> Result<(usize, u64), ResidentPersistentTermRejection> {
        let version = self.snapshot_version();
        Ok((version.len(), version.memory_bytes()?))
    }
}

impl Drop for PersistentTermTable {
    fn drop(&mut self) {
        let state = self
            .current
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.runtime_attached = false;
        drop(std::mem::take(&mut state.publishers));
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::VmIdentityRuntimeOwner;
    use std::collections::VecDeque;
    use std::sync::{Arc, Barrier, mpsc};

    use super::*;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    fn runtime_table(
        publication: FragmentVmDomain,
    ) -> (
        PersistentTermTable,
        std::sync::Arc<RuntimeLiteralReleaseQueue>,
    ) {
        let queue = RuntimeLiteralReleaseQueue::new();
        (
            PersistentTermTable::new_runtime_in_domain(publication, std::sync::Arc::clone(&queue)),
            queue,
        )
    }

    struct ReentrantResource {
        table: std::sync::Weak<PersistentTermTable>,
        drops: Arc<std::sync::atomic::AtomicUsize>,
        unlocked: Arc<std::sync::atomic::AtomicBool>,
        panic: bool,
    }

    impl Drop for ReentrantResource {
        fn drop(&mut self) {
            use std::sync::atomic::Ordering;
            let table = self.table.upgrade().unwrap();
            self.unlocked
                .fetch_and(table.current.try_write().is_ok(), Ordering::SeqCst);
            self.drops.fetch_add(1, Ordering::SeqCst);
            if self.panic {
                panic!("persistent table test resource retirement");
            }
        }
    }

    impl dreamvm_term::ErasedResource for ReentrantResource {
        fn is_closed(&self) -> bool {
            false
        }
        fn force_close(&self) {}
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[test]
    fn table_retires_query_candidates_and_inline_value_keys_outside_loans() {
        use dreamvm_term::{
            AtomIndex, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner,
            ResourceRef, TermBuildRootMap, VmIdentityRuntimeOwner,
        };
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let (table, queue) = runtime_table(lease.fragment_publication_domain());
        let table = Arc::new(table);
        let drops = Arc::new(AtomicUsize::new(0));
        let unlocked = Arc::new(AtomicBool::new(true));
        let resource = |panic| {
            ResourceRef::from_erased(
                Arc::new(ReentrantResource {
                    table: Arc::downgrade(&table),
                    drops: drops.clone(),
                    unlocked: unlocked.clone(),
                    panic,
                }),
                "ReentrantResource",
            )
        };
        let term = |resource| {
            let prepared = PreparedTermBuildPlan::build(0, |builder, _| {
                let resource = builder.resource(resource)?;
                builder.select_result(resource)
            })
            .unwrap()
            .prepare_same_vm_process_term_build(
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
            )
            .unwrap();
            let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
            let built = heap
                .install_prepared_term_build(
                    &lease,
                    Box::new([]),
                    RegionSetFragmentInstallVHeapBase::default(),
                    prepared,
                )
                .unwrap();
            let mut retirement = None;
            let detached =
                heap.detach_fragment_root_batch(&lease, &[built.exported_root], &mut retirement);
            if let Some(cancellation) = retirement.take() {
                cancellation
                    .retire()
                    .expect("query candidate cancellation retires after owner use");
            }
            let value = detached
                .result
                .unwrap()
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap();
            drop(heap);
            value
        };
        // A missing lookup releases its query only after the read snapshot.
        assert!(table.lookup(term(resource(false))).unwrap().is_none());
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        // Insert-if-absent consumes this different candidate without storing it.
        table.put(small(1), small(7)).unwrap();
        assert_eq!(
            table.put_new(small(1), term(resource(false))).unwrap(),
            ResidentPutNewOutcome::AlreadyPresentDifferent
        );
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        let shared = resource(false);
        let key = term(shared.clone());
        let query = term(shared);
        table.put(key, small(7)).unwrap();
        table.put(query.clone(), small(7)).unwrap();
        assert_eq!(drops.load(Ordering::SeqCst), 2);
        assert!(table.erase(query).unwrap());
        assert_eq!(drops.load(Ordering::SeqCst), 3);
        // The original Store terminal independently contains both hostile keys.
        table.put(term(resource(true)), small(7)).unwrap();
        table.put(term(resource(true)), small(9)).unwrap();
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| table.erase_all())).is_ok()
        );
        assert_eq!(drops.load(Ordering::SeqCst), 5);
        assert!(unlocked.load(Ordering::SeqCst));
        assert!(!queue.has_pending());
        assert_eq!(table.info().unwrap().0, 0);
    }

    #[test]
    fn successful_publication_reserves_shared_literal_retirement_before_visibility() {
        use dreamvm_term::external_manifest::ExternalManifestVmOwner;
        use dreamvm_term::{
            FragmentObjectShape, FragmentRootShape, FragmentVmOwner, ObjectKind, SegmentId,
            WordCount, WordOffset, execution_word_proof,
        };

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, fragments) = FragmentVmOwner::new(vm.clone(), manifest).unwrap();
        let tuple = |value| {
            let proof = execution_word_proof();
            let id = SegmentId::new(1).unwrap();
            let offset = WordOffset::new(0).unwrap();
            let segment = proof.structural_fragment_segment(
                id,
                WordCount::new(2).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                    proof.fragment_small(value).unwrap(),
                ],
                vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)],
            );
            let candidate = proof.fragment_storage_seal_candidate(
                vec![segment],
                vec![proof.fragment_root_location(FragmentRootShape::Boxed, id, offset)],
            );
            let (storage, _) = candidate.seal().unwrap().into_parts();
            fragments
                .begin_local(storage, fragments.empty_local_manifest().unwrap())
                .unwrap()
                .seal()
                .unwrap()
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap()
        };

        let (table, queue) = runtime_table(fragments.clone());
        table.put(small(1), tuple(7)).unwrap();
        let old = table.lookup(small(1)).unwrap().unwrap();
        let snapshot = table.snapshot_version();
        assert_eq!(old.persistent_value_is_published(), Some(true));
        table.put(small(1), tuple(8)).unwrap();
        table.put(small(2), tuple(9)).unwrap();
        assert!(queue.has_pending());
        assert_eq!(old.persistent_value_is_published(), Some(false));
        assert!(old.has_same_retained_root(&snapshot.lookup(small(1)).unwrap().unwrap()));

        REFUSE_RELEASE_RESERVATION.with(|refuse| refuse.set(true));
        let refused = table.put(small(1), tuple(11)).unwrap_err();
        let (key, value, rejection) = refused.into_parts();
        assert!(rejection.is_allocation());
        assert_eq!(key.as_portable_small(), Some(1));
        assert_eq!(value.persistent_value_is_published(), None);
        assert!(queue.has_pending());
        let current = table.lookup(small(1)).unwrap().unwrap();
        assert_eq!(current.persistent_value_is_published(), Some(true));

        table.put(key, value).unwrap();
        let new = table.lookup(small(1)).unwrap().unwrap();
        assert_eq!(new.persistent_value_is_published(), Some(true));
        assert_eq!(current.persistent_value_is_published(), Some(false));
        assert!(queue.has_pending());

        let erased = table.lookup(small(2)).unwrap().unwrap();
        assert!(table.erase(small(2)).unwrap());
        assert_eq!(erased.persistent_value_is_published(), Some(false));
        assert!(!table.erase(small(2)).unwrap());
        assert!(queue.has_pending());

        table.erase_all().unwrap();
        assert_eq!(new.persistent_value_is_published(), Some(false));
        assert!(queue.has_pending());
        assert_eq!(table.info().unwrap().0, 0);
        table.finish_runtime_releases().unwrap();
        assert!(!queue.has_pending());

        // Standalone Rust storage has no dispatcher that can drain LC work.
        // Old snapshots still own their original source across replacements.
        let standalone = PersistentTermTable::new_in_domain(fragments.clone());
        standalone.put(small(1), tuple(17)).unwrap();
        let retained = standalone.lookup(small(1)).unwrap().unwrap();
        let snapshot = standalone.snapshot_version();
        for value in 18..50 {
            standalone.put(small(1), tuple(value)).unwrap();
        }
        assert!(standalone.erase(small(1)).unwrap());
        assert_eq!(retained.persistent_value_is_published(), Some(false));
        assert!(retained.has_same_retained_root(&snapshot.lookup(small(1)).unwrap().unwrap()));

        // The actual runtime stop boundary retires its remaining queue despite
        // arbitrary Rust readers, then retained table handles are standalone.
        table.put(small(1), tuple(53)).unwrap();
        let stopped = table.lookup(small(1)).unwrap().unwrap();
        assert!(table.erase(small(1)).unwrap());
        assert!(!queue.has_pending());
        table.finish_runtime_releases().unwrap();
        assert_eq!(stopped.persistent_value_is_published(), Some(false));
        assert!(!queue.has_pending());
        table.put(small(1), tuple(59)).unwrap();
        table.erase_all().unwrap();
        table.finish_runtime_releases().unwrap();
    }

    #[test]
    fn copy_only_bindings_retire_without_dispatcher_work() {
        use dreamvm_term::{
            PreparedModuleLiteralValueBatch, PreparedTermBuildPlan,
            RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap,
        };
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let copy_only = || {
            let plan = PreparedTermBuildPlan::build(0, |builder, _| {
                let module = builder.atom(
                    dreamvm_term::atom_registry::intern("copy_only_module")
                        .atom()
                        .clone(),
                )?;
                let name = builder.atom(
                    dreamvm_term::atom_registry::intern("copy_only_record")
                        .atom()
                        .clone(),
                )?;
                let record = builder.native_record(module, name, false, &[])?;
                builder.select_result(record)
            })
            .unwrap();
            let prepared = plan
                .prepare_same_vm_native_record_term_build(
                    PreparedModuleLiteralValueBatch::empty(),
                    |atom| {
                        Ok::<_, core::convert::Infallible>(
                            dreamvm_term::atom_registry::intern_atom(&atom),
                        )
                    },
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                )
                .unwrap();
            let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
            let committed = owner
                .install_prepared_same_vm_module_literal_term_build(
                    &lease,
                    Box::new([]),
                    prepared,
                    RegionSetFragmentInstallVHeapBase::default(),
                )
                .unwrap();
            let mut retirement = None;
            let detached = owner.detach_fragment_root_batch(
                &lease,
                &[committed.exported_root],
                &mut retirement,
            );
            drop(owner);
            if let Some(cancellation) = retirement.take() {
                cancellation
                    .retire()
                    .expect("copy-only candidate cancellation retires after owner drop");
            }
            detached
                .result
                .unwrap()
                .fragment
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap()
        };
        let (table, queue) = runtime_table(lease.fragment_publication_domain());
        table.put(small(1), copy_only()).unwrap();
        let retained = table.lookup(small(1)).unwrap().unwrap();
        table.put(small(1), copy_only()).unwrap();
        assert_eq!(retained.persistent_value_is_published(), Some(true));
        table.put(small(2), copy_only()).unwrap();
        assert!(table.erase(small(1)).unwrap());
        assert_eq!(retained.persistent_value_is_published(), Some(false));
        assert!(!queue.has_pending());
        table.erase_all().unwrap();
        assert!(!queue.has_pending());
        table.finish_runtime_releases().unwrap();
    }

    #[test]
    fn empty_tuple_bindings_retire_without_dispatcher_work() {
        use dreamvm_term::external_manifest::ExternalManifestVmOwner;
        use dreamvm_term::{
            FragmentObjectShape, FragmentRootShape, FragmentVmOwner, ObjectKind, SegmentId,
            WordCount, WordOffset, execution_word_proof,
        };

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, fragments) = FragmentVmOwner::new(vm.clone(), manifest).unwrap();
        let legacy_empty = || {
            let proof = execution_word_proof();
            let id = SegmentId::new(1).unwrap();
            let offset = WordOffset::new(0).unwrap();
            let segment = proof.structural_fragment_segment(
                id,
                WordCount::new(1).unwrap(),
                vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
                vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)],
            );
            let candidate = proof.fragment_storage_seal_candidate(
                vec![segment],
                vec![proof.fragment_root_location(FragmentRootShape::Boxed, id, offset)],
            );
            let (storage, _) = candidate.seal().unwrap().into_parts();
            fragments
                .begin_local(storage, fragments.empty_local_manifest().unwrap())
                .unwrap()
                .seal()
                .unwrap()
                .into_owned_roots()
                .unwrap()
                .into_terms()
                .next()
                .unwrap()
        };
        let (table, queue) = runtime_table(fragments.clone());
        table.put(small(1), legacy_empty()).unwrap();
        let retained = table.lookup(small(1)).unwrap().unwrap();
        table.put(small(1), legacy_empty()).unwrap();
        let mut shape = dreamvm_term::OwnedTermExactCompareWorkspace::for_container_shape(
            retained.clone(),
            VecDeque::new(),
        );
        loop {
            match shape
                .resume_container_shape(1)
                .unwrap_or_else(|_| panic!("the retained empty tuple has a valid shape"))
            {
                dreamvm_term::OwnedTermContainerShapeProgress::Pending { .. } => {}
                dreamvm_term::OwnedTermContainerShapeProgress::Ready { shape, .. } => {
                    assert_eq!(
                        shape,
                        dreamvm_term::OwnedTermContainerShape::Tuple { arity: 0 }
                    );
                    break;
                }
            }
        }
        assert_eq!(retained.persistent_value_is_published(), None);
        table.put(small(2), legacy_empty()).unwrap();
        assert!(table.erase(small(1)).unwrap());
        assert_eq!(retained.persistent_value_is_published(), None);
        assert!(!queue.has_pending());
        table.erase_all().unwrap();
        assert!(!queue.has_pending());
        table.finish_runtime_releases().unwrap();
    }

    #[test]
    fn tables_in_distinct_vm_domains_never_share_publication() {
        let first_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (first_owner, _first_lease) = first_runtime.claim_term_domain_owner().unwrap();
        let second_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (second_owner, _second_lease) = second_runtime.claim_term_domain_owner().unwrap();
        let first = PersistentTermTable::new_in_domain(first_owner.fragment_publication_domain());
        let second = PersistentTermTable::new_in_domain(second_owner.fragment_publication_domain());
        assert!(!first.vm_domain().same_vm(second.vm_domain()));
        first.put(small(1), small(10)).unwrap();
        assert!(second.lookup(small(1)).unwrap().is_none());
        assert_eq!(first.info().unwrap().0, 1);
        assert_eq!(second.info().unwrap().0, 0);
    }

    #[test]
    fn concurrent_put_new_publishes_one_exact_winner() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
        let table = Arc::new(PersistentTermTable::new_in_domain(
            owner.fragment_publication_domain(),
        ));
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();
        for value in [10, 20] {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender.send(table.put_new(small(7), small(value))).unwrap();
            }));
        }
        start.wait();
        let first = receiver.recv().unwrap().unwrap();
        let second = receiver.recv().unwrap().unwrap();
        for writer in writers {
            writer.join().unwrap();
        }
        assert!(matches!(
            (first, second),
            (
                ResidentPutNewOutcome::Inserted,
                ResidentPutNewOutcome::AlreadyPresentDifferent
            ) | (
                ResidentPutNewOutcome::AlreadyPresentDifferent,
                ResidentPutNewOutcome::Inserted
            )
        ));
        assert_eq!(table.info().unwrap().0, 1);
    }

    #[test]
    fn concurrent_put_if_changed_publishes_one_identical_candidate() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
        let table = Arc::new(PersistentTermTable::new_in_domain(
            owner.fragment_publication_domain(),
        ));
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();
        for _ in 0..2 {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender
                    .send(table.put_if_changed(small(7), small(10)))
                    .unwrap();
            }));
        }
        start.wait();
        let first = receiver.recv().unwrap().unwrap();
        let second = receiver.recv().unwrap().unwrap();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_ne!(first, second, "only one identical candidate may publish");
        assert!(!table.put_if_changed(small(7), small(10)).unwrap());
        assert!(table.put_if_changed(small(7), small(11)).unwrap());
        assert_eq!(
            table.lookup(small(7)).unwrap().unwrap().as_portable_small(),
            Some(11)
        );
    }

    #[test]
    fn a_panic_under_the_publication_lock_does_not_poison_later_operations() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
        let table = Arc::new(PersistentTermTable::new_in_domain(
            owner.fragment_publication_domain(),
        ));
        table.put(small(1), small(10)).unwrap();
        let panicking = Arc::clone(&table);
        let outcome = std::thread::spawn(move || {
            let _held = panicking.write();
            panic!("simulated Store invariant failure under the write claim");
        })
        .join();
        assert!(outcome.is_err());

        assert_eq!(
            table.lookup(small(1)).unwrap().unwrap().as_portable_small(),
            Some(10)
        );
        table.put(small(2), small(20)).unwrap();
        assert_eq!(table.info().unwrap().0, 2);
    }

    #[test]
    fn table_with_borrowed_candidates_exposes_inline_entries() {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime.claim_term_domain_owner().unwrap();
        let table = PersistentTermTable::new_in_domain(owner.fragment_publication_domain());
        table.put(small(42), small(110)).unwrap();

        let proof = dreamvm_term::execution_word_proof();
        let key_word = proof.small(42).unwrap();
        let expected_value = proof.small(110).unwrap();
        let mut heap = dreamvm_term::RegionSetOwner::new_empty(&lease).unwrap();
        let exact_hash = heap
            .with_owner_term_ref(key_word, |r| r.exact_hash().unwrap())
            .unwrap();
        let matched = table
            .with_borrowed_candidates(exact_hash, |candidates| {
                assert_eq!(candidates.len(), 1);
                assert!(!candidates.is_empty());
                let mut cmp = None;
                heap.with_owner_term_ref(key_word, |r| {
                    cmp = Some(
                        candidates
                            .compare_candidate_key_bounded(0, &r, |_| None, 64)
                            .unwrap(),
                    );
                })
                .unwrap();
                cmp
            })
            .unwrap();
        let value = {
            let mut seg_state = dreamvm_term::RegionSetSegmentState::default();
            let segment = heap.open_segment(&mut seg_state);
            table
                .with_borrowed_candidates(exact_hash, |candidates| {
                    candidates
                        .materialize_candidate_value(0, &segment, |_| None)
                        .unwrap()
                })
                .unwrap()
        };
        assert_eq!(matched, Some(Some((true, 1))));
        assert_eq!(value, Some(expected_value));
        assert!(
            table
                .with_borrowed_candidates(exact_hash ^ 1, |candidates| candidates.is_empty())
                .unwrap()
        );
        drop(heap);
    }
}
