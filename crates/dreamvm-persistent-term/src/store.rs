//! Per-VM table authority over immutable resident-term Store versions.

use std::collections::VecDeque;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{
    OwnedTerm, OwnedTermCohort, Pid, ResidentPersistentTermCohortMutationFailure,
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
    releases: VecDeque<PendingLiteralRelease>,
    runtime_attached: bool,
}

struct PendingLiteralRelease {
    source: ResidentPersistentTermRelease,
    targets: Option<LiteralReleaseTargets>,
}

struct LiteralReleaseTargets {
    pids: Vec<Pid>,
    next: usize,
}

/// One step of the original retired-value fanout.
#[doc(hidden)]
pub enum PersistentTermReleaseFanout<R> {
    /// No removed binding is waiting for release.
    Empty,
    /// One original target was attempted; its cursor advances only on commit.
    Target(R),
    /// Every original target has accepted its source or ceased to exist.
    /// The caller retires this original source outside the table loan.
    Complete(ResidentPersistentTermRelease),
}

impl From<ResidentPersistentTermRelease> for PendingLiteralRelease {
    fn from(source: ResidentPersistentTermRelease) -> Self {
        Self {
            source,
            targets: None,
        }
    }
}

impl PersistentTermState {
    fn reserve_release(&mut self) -> bool {
        if !self.runtime_attached {
            return true;
        }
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
    ) -> Option<ResidentPersistentTermRelease> {
        if let Some(release) = release {
            release.retire();
            self.version = replacement;
            if self.runtime_attached && release.requires_literal_collection() {
                self.releases.push_back(release.into());
                None
            } else {
                Some(release)
            }
        } else {
            self.version = replacement;
            None
        }
    }
}

fn retire_release_roots(
    releases: impl IntoIterator<Item = ResidentPersistentTermRelease>,
) -> std::thread::Result<()> {
    let mut first = None;
    for source in releases {
        let (key, value) = source.into_original_roots();
        for root in [key, value] {
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(root)))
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
    }
    first.map_or(Ok(()), Err)
}

impl PersistentTermTable {
    /// Create an empty standalone table in one exact VM identity domain.
    ///
    /// Removed bindings retire immediately outside the table lock. A table
    /// without an attached VM has no process fanout owner to retain them.
    #[must_use]
    pub fn new_in_domain(vm: VmIdentityDomain) -> Self {
        Self::new(vm, false)
    }

    /// Create the table attached to one actual scheduler environment.
    /// Its last scheduler owner must finish the retained release queue.
    #[must_use]
    #[doc(hidden)]
    pub fn new_runtime_in_domain(vm: VmIdentityDomain) -> Self {
        Self::new(vm, true)
    }

    fn new(vm: VmIdentityDomain, runtime_attached: bool) -> Self {
        Self {
            current: RwLock::new(PersistentTermState {
                version: ResidentPersistentTermStoreVersion::new(vm.clone()),
                releases: VecDeque::new(),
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
    pub fn finish_runtime_releases(&self) -> std::thread::Result<()> {
        let releases = {
            let mut current = self.write();
            current.runtime_attached = false;
            std::mem::take(&mut current.releases)
        };
        retire_release_roots(releases.into_iter().map(|release| release.source))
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
        let unqueued = replacement.and_then(|replacement| current.publish(replacement, release));
        drop(current);
        retire_release_roots(unqueued)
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermCohortMutationFailure::allocation_refused(cohort));
        }
        let (replacement, release) = current.version.put_cohort(cohort)?.into_parts();
        let unqueued = replacement.and_then(|replacement| current.publish(replacement, release));
        drop(current);
        retire_release_roots(unqueued)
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
        if !current.reserve_release() {
            return Err(ResidentPersistentTermMutationFailure::allocation_refused(
                key, value,
            ));
        }
        let mutation = current.version.put_if_changed(key, value)?;
        match mutation.outcome() {
            ResidentPersistentTermPutNewOutcome::Inserted => {
                let (replacement, release) = mutation.into_parts();
                let unqueued = current.publish(
                    replacement.expect("a changed persistent term prepares one Store version"),
                    release,
                );
                drop(current);
                retire_release_roots(unqueued)
                    .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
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
        let unqueued = current.publish(replacement, release);
        drop(current);
        retire_release_roots(unqueued)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(removed)
    }

    #[cfg(test)]
    fn take_retired_value(&self) -> Option<ResidentPersistentTermRelease> {
        self.write()
            .releases
            .pop_front()
            .map(|release| release.source)
    }

    /// Lend one target of the oldest retired binding under its publication lock.
    ///
    /// The live-address snapshot is captured once, after retirement. The
    /// publisher calls `commit` only after the original ingress accepts the
    /// request, or after proving that exact target absent. Refusal leaves the
    /// same target selected. The commit must run in the publication tail, so a
    /// later wake or reconciliation incident cannot replay an accepted request.
    /// Neither callback may reenter this table.
    ///
    /// # Errors
    ///
    /// Returns snapshot storage refusal without changing the cursor or source.
    ///
    /// # Panics
    ///
    /// Panics if the publisher commits the same original target twice.
    #[doc(hidden)]
    pub fn with_next_retired_value_target<R>(
        &self,
        snapshot: impl FnOnce() -> Result<Vec<Pid>, std::collections::TryReserveError>,
        publish: impl FnOnce(&Pid, ResidentPersistentTermRelease, &mut dyn FnMut()) -> R,
    ) -> Result<PersistentTermReleaseFanout<R>, std::collections::TryReserveError> {
        let mut current = self.write();
        let Some(release) = current.releases.front_mut() else {
            return Ok(PersistentTermReleaseFanout::Empty);
        };
        if release.targets.is_none() {
            release.targets = Some(LiteralReleaseTargets {
                pids: snapshot()?,
                next: 0,
            });
        }
        let targets = release.targets.as_mut().expect("the snapshot was admitted");
        let Some(pid) = targets.pids.get(targets.next) else {
            let release = current
                .releases
                .pop_front()
                .expect("the source is retained");
            return Ok(PersistentTermReleaseFanout::Complete(release.source));
        };
        let pid = pid.clone();
        let source = release.source.clone();
        let mut current = Some(current);
        let mut committed = false;
        let mut commit = || {
            assert!(!committed, "one original release target commits once");
            current
                .as_mut()
                .expect("the original publication loan is held")
                .releases
                .front_mut()
                .expect("the original source remains first")
                .targets
                .as_mut()
                .expect("the original target snapshot is retained")
                .next += 1;
            committed = true;
            // Reconciliation and wakes follow the accepted ingress tail.
            // Release this table loan before those external effects can run.
            drop(current.take());
        };
        let result = publish(&pid, source, &mut commit);
        Ok(PersistentTermReleaseFanout::Target(result))
    }

    /// Whether the original dispatcher still owes a captured target or source.
    #[must_use]
    #[doc(hidden)]
    pub fn has_pending_retired_values(&self) -> bool {
        !self.read().releases.is_empty()
    }

    /// Atomically replace the current table with one empty same-VM version.
    ///
    /// # Errors
    ///
    /// Returns a storage rejection before publication or binding retirement.
    pub fn erase_all(&self) -> Result<(), ResidentPersistentTermRejection> {
        let mut current = self.write();
        let mut releases = current.version.prepare_all_releases()?;
        if current.runtime_attached {
            current.releases.try_reserve(releases.len()).map_err(|_| {
                ResidentPersistentTermRejection::Allocation {
                    stage: "persistent-term retired source queue",
                }
            })?;
        }
        for release in &releases {
            release.retire();
        }
        current.version = ResidentPersistentTermStoreVersion::new(self.vm.clone());
        if current.runtime_attached {
            current.releases.extend(
                releases
                    .extract_if(.., |release| release.requires_literal_collection())
                    .map(Into::into),
            );
        }
        drop(current);
        retire_release_roots(releases)
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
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

        let pids = [vm.mint_pid(17, 0).unwrap(), vm.mint_pid(18, 0).unwrap()];
        let table = PersistentTermTable::new_runtime_in_domain(vm);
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
        let snapshot_refusal = table.with_next_retired_value_target(
            || {
                let mut capacity = Vec::<Pid>::new();
                capacity.try_reserve_exact(usize::MAX)?;
                Ok(capacity)
            },
            |_, _, _| panic!("snapshot refusal keeps the source unpublished"),
        );
        assert!(snapshot_refusal.is_err());
        let first = table.with_next_retired_value_target(
            || Ok(pids.to_vec()),
            |pid, source, _commit| {
                assert_eq!(pid, &pids[0]);
                assert!(new.has_same_retained_root(&source.original_roots().1));
                // Carrier refusal keeps this exact target selected.
            },
        );
        assert!(matches!(first, Ok(PersistentTermReleaseFanout::Target(()))));
        let incident = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = table.with_next_retired_value_target(
                || panic!("the original snapshot survives retry"),
                |pid, _source, commit| {
                    assert_eq!(pid, &pids[0]);
                    commit();
                    assert!(
                        table.current.try_read().is_ok(),
                        "accepted wake effects no longer hold the table publication loan"
                    );
                    panic!("post-publication wake incident");
                },
            );
        }));
        assert!(incident.is_err());
        let second = table.with_next_retired_value_target(
            || panic!("no replacement snapshot after an accepted prefix"),
            |pid, source, commit| {
                assert_eq!(pid, &pids[1]);
                assert!(new.has_same_retained_root(&source.original_roots().1));
                commit();
            },
        );
        assert!(matches!(
            second,
            Ok(PersistentTermReleaseFanout::Target(()))
        ));
        let complete = table
            .with_next_retired_value_target(
                || panic!("completion retains the original snapshot"),
                |_, _, _| panic!("each target is selected once"),
            )
            .unwrap();
        let PersistentTermReleaseFanout::Complete(source) = complete else {
            panic!("the completed fanout returns its original source off-loan");
        };
        assert!(new.has_same_retained_root(&source.original_roots().1));
        assert!(table.take_retired_value().is_none());
        assert_eq!(table.info().unwrap().0, 0);

        // Standalone Rust storage has no dispatcher that can drain LC work.
        // Old snapshots still own their original source across replacements.
        let standalone = PersistentTermTable::new_in_domain(table.vm_domain().clone());
        standalone.put(small(1), tuple(17)).unwrap();
        let retained = standalone.lookup(small(1)).unwrap().unwrap();
        let snapshot = standalone.snapshot_version();
        for value in 18..50 {
            standalone.put(small(1), tuple(value)).unwrap();
        }
        assert!(standalone.erase(small(1)).unwrap());
        assert_eq!(retained.persistent_value_is_published(), Some(false));
        assert!(retained.has_same_retained_root(&snapshot.lookup(small(1)).unwrap().unwrap()));
        assert!(standalone.take_retired_value().is_none());

        // The actual runtime stop boundary retires its remaining queue despite
        // arbitrary Rust readers, then retained table handles are standalone.
        table.put(small(1), tuple(53)).unwrap();
        let stopped = table.lookup(small(1)).unwrap().unwrap();
        assert!(table.erase(small(1)).unwrap());
        assert_eq!(table.read().releases.len(), 1);
        table.finish_runtime_releases().unwrap();
        assert_eq!(stopped.persistent_value_is_published(), Some(false));
        assert!(table.take_retired_value().is_none());
        table.put(small(1), tuple(59)).unwrap();
        table.erase_all().unwrap();
        assert!(table.take_retired_value().is_none());
        table.finish_runtime_releases().unwrap();
    }

    #[test]
    fn copy_only_bindings_retire_without_dispatcher_work() {
        use dreamvm_term::external_manifest::ExternalManifestVmOwner;
        use dreamvm_term::{
            FragmentObjectShape, FragmentRootShape, FragmentVmOwner, ObjectKind, SegmentId,
            WordCount, WordOffset, execution_word_proof,
        };

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, fragments) = FragmentVmOwner::new(vm.clone(), manifest).unwrap();
        let map = || {
            let proof = execution_word_proof();
            let id = SegmentId::new(1).unwrap();
            let offset = WordOffset::new(0).unwrap();
            let segment = proof.structural_fragment_segment(
                id,
                WordCount::new(3).unwrap(),
                vec![
                    proof.fragment_header(ObjectKind::FlatMap, 2).unwrap(),
                    proof.fragment_small(1).unwrap(),
                    proof.fragment_small(7).unwrap(),
                ],
                vec![proof.fragment_object_start(offset, FragmentObjectShape::FlatMap)],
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
        let table = PersistentTermTable::new_runtime_in_domain(vm);
        table.put(small(1), map()).unwrap();
        let retained = table.lookup(small(1)).unwrap().unwrap();
        table.put(small(1), map()).unwrap();
        assert_eq!(retained.persistent_value_is_published(), Some(true));
        table.put(small(2), map()).unwrap();
        assert!(table.erase(small(1)).unwrap());
        assert_eq!(retained.persistent_value_is_published(), Some(false));
        assert!(table.take_retired_value().is_none());
        table.erase_all().unwrap();
        assert!(table.take_retired_value().is_none());
        table.finish_runtime_releases().unwrap();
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
