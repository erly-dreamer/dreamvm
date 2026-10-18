//! Per-VM table authority over immutable resident-term Store versions.

use std::collections::VecDeque;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{
    OwnedTerm, OwnedTermCohort, ResidentPersistentTermCohortMutationFailure,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermLookupFailure, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermPutNewOutcome, ResidentPersistentTermRejection,
    ResidentPersistentTermRelease, ResidentPersistentTermSnapshot,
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
    releases: VecDeque<ResidentPersistentTermRelease>,
}

impl PersistentTermState {
    fn reserve_release(&mut self) -> bool {
        #[cfg(test)]
        if REFUSE_RELEASE_RESERVATION.with(|refuse| refuse.replace(false)) {
            return false;
        }
        self.releases.try_reserve(1).is_ok()
    }

    fn publish(
        &mut self,
        replacement: ResidentPersistentTermStoreVersion,
        release: Option<ResidentPersistentTermRelease>,
    ) {
        if let Some(release) = release {
            release.retire();
            self.releases.push_back(release);
        }
        self.version = replacement;
    }
}

impl PersistentTermTable {
    /// Create an empty table in one exact VM identity domain.
    #[must_use]
    pub fn new_in_domain(vm: VmIdentityDomain) -> Self {
        Self {
            current: RwLock::new(PersistentTermState {
                version: ResidentPersistentTermStoreVersion::new(vm.clone()),
                releases: VecDeque::new(),
            }),
            vm,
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

    /// Look up one independently owned key in the exact current version.
    ///
    /// # Errors
    ///
    /// Returns the original key with its semantic or projection rejection.
    pub fn lookup(
        &self,
        key: OwnedTerm,
    ) -> Result<Option<OwnedTerm>, ResidentPersistentTermLookupFailure> {
        self.read().version.lookup(key)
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                key, value,
            ));
        }
        let (replacement, release) = current.version.put(key, value)?.into_parts();
        if let Some(replacement) = replacement {
            current.publish(replacement, release);
        }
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermCohortMutationFailure::allocation_refused(cohort));
        }
        let (replacement, release) = current.version.put_cohort(cohort)?.into_parts();
        if let Some(replacement) = replacement {
            current.publish(replacement, release);
        }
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                key, value,
            ));
        }
        let mutation = current.version.put_if_changed(key, value)?;
        match mutation.outcome() {
            ResidentPersistentTermPutNewOutcome::Inserted => {
                let (replacement, release) = mutation.into_parts();
                current.publish(
                    replacement.expect("a changed persistent term prepares one Store version"),
                    release,
                );
                Ok(true)
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame => {
                debug_assert!(mutation.into_version().is_none());
                Ok(false)
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent => {
                unreachable!("put_if_changed replaces every different value")
            }
        }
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
        let mutation = current.version.put_new(key, value)?;
        let outcome = mutation.outcome();
        if outcome == ResidentPutNewOutcome::Inserted {
            current.version = mutation
                .into_version()
                .expect("an inserted persistent term prepares one Store version");
        } else {
            debug_assert!(mutation.into_version().is_none());
        }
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
        let mutation = current.version.put_new_cohort(cohort)?;
        let outcome = mutation.outcome();
        if outcome == ResidentPutNewOutcome::Inserted {
            current.version = mutation
                .into_version()
                .expect("an inserted persistent-term cohort prepares one Store version");
        } else {
            debug_assert!(mutation.into_version().is_none());
        }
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermEraseFailure::allocation_refused(key));
        }
        let erased = current.version.erase(key)?;
        let removed = erased.removed();
        let (replacement, release) = erased.into_parts();
        current.publish(replacement, release);
        Ok(removed)
    }

    /// Take the oldest actually retired source for its finite release pass.
    ///
    /// The caller owns the original entry after this move. It must retain it
    /// until every selected target has completed or terminated.
    #[doc(hidden)]
    pub fn take_retired_value(&self) -> Option<ResidentPersistentTermRelease> {
        self.write().releases.pop_front()
    }

    /// Atomically replace the current table with one empty same-VM version.
    ///
    /// # Errors
    ///
    /// Returns a storage rejection before publication or binding retirement.
    pub fn erase_all(&self) -> Result<(), ResidentPersistentTermRejection> {
        let mut current = self.write();
        let releases = current.version.prepare_all_releases()?;
        current.releases.try_reserve(releases.len()).map_err(|_| {
            ResidentPersistentTermRejection::Allocation {
                stage: "persistent-term retired source queue",
            }
        })?;
        for release in releases {
            release.retire();
            current.releases.push_back(release);
        }
        current.version = ResidentPersistentTermStoreVersion::new(self.vm.clone());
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

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier, mpsc};

    use super::*;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    #[test]
    fn successful_publication_retires_original_sources_after_capacity_admission() {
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

        let table = PersistentTermTable::new_in_domain(vm);
        table.put(small(1), tuple(7)).unwrap();
        let old = table.lookup(small(1)).unwrap().unwrap();
        let snapshot = table.snapshot_version();
        assert_eq!(old.persistent_value_is_published(), Some(true));
        table.put(small(1), tuple(7)).unwrap();
        table.put(small(2), tuple(9)).unwrap();
        assert!(table.take_retired_value().is_none());
        assert_eq!(old.persistent_value_is_published(), Some(true));

        REFUSE_RELEASE_RESERVATION.with(|refuse| refuse.set(true));
        let refused = table.put(small(1), tuple(11)).unwrap_err();
        let (key, value, rejection) = refused.into_parts();
        assert!(rejection.is_allocation());
        assert_eq!(key.as_portable_small(), Some(1));
        assert_eq!(value.persistent_value_is_published(), None);
        assert!(table.take_retired_value().is_none());
        assert_eq!(old.persistent_value_is_published(), Some(true));
        assert!(old.has_same_retained_root(&table.lookup(small(1)).unwrap().unwrap()));

        table.put(key, value).unwrap();
        let retired = table.take_retired_value().unwrap();
        assert!(!retired.is_published());
        assert_eq!(old.persistent_value_is_published(), Some(false));
        assert!(old.has_same_retained_root(&retired.original_roots().1));
        assert!(old.has_same_retained_root(&snapshot.lookup(small(1)).unwrap().unwrap()));
        let new = table.lookup(small(1)).unwrap().unwrap();
        assert_eq!(new.persistent_value_is_published(), Some(true));
        assert!(!old.has_same_retained_root(&new));
        assert!(table.take_retired_value().is_none());

        let erased = table.lookup(small(2)).unwrap().unwrap();
        assert!(table.erase(small(2)).unwrap());
        assert_eq!(erased.persistent_value_is_published(), Some(false));
        assert!(
            erased.has_same_retained_root(&table.take_retired_value().unwrap().original_roots().1)
        );
        assert!(!table.erase(small(2)).unwrap());
        assert!(table.take_retired_value().is_none());

        table.erase_all().unwrap();
        assert_eq!(new.persistent_value_is_published(), Some(false));
        assert!(
            new.has_same_retained_root(&table.take_retired_value().unwrap().original_roots().1)
        );
        assert!(table.take_retired_value().is_none());
        assert_eq!(table.info().unwrap().0, 0);
    }

    #[test]
    fn tables_in_distinct_vm_domains_never_share_publication() {
        let first = PersistentTermTable::new_in_domain(VmIdentityDomain::new());
        let second = PersistentTermTable::new_in_domain(VmIdentityDomain::new());
        assert!(!first.vm_domain().same_vm(second.vm_domain()));
        first.put(small(1), small(10)).unwrap();
        assert!(second.lookup(small(1)).unwrap().is_none());
        assert_eq!(first.info().unwrap().0, 1);
        assert_eq!(second.info().unwrap().0, 0);
    }

    #[test]
    fn concurrent_put_new_publishes_one_exact_winner() {
        let table = Arc::new(PersistentTermTable::new_in_domain(VmIdentityDomain::new()));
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
        let table = Arc::new(PersistentTermTable::new_in_domain(VmIdentityDomain::new()));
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
        let table = Arc::new(PersistentTermTable::new_in_domain(VmIdentityDomain::new()));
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
}
