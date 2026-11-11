//! Selected ETS table-owned Store publication.
//!
//! The term crate owns the persistent roots. This layer adds one ETS table
//! identity and publication generation, so semantic preparation can happen
//! without a table lock and the final version swap is allocation-free.

use std::sync::RwLock;

use dreamvm_alloc::{AccountingContext, AllocationCategory};
use dreamvm_term::{
    OwnedTerm, ResidentEtsHashCandidate, ResidentEtsHashMutationFailure,
    ResidentEtsHashPreparedMutation, ResidentEtsHashPreparedRemoval, ResidentEtsHashQueryRoute,
    ResidentEtsHashRemovalFailure, ResidentEtsHashSelectedRoute, ResidentEtsHashSnapshot,
    ResidentEtsHashStatistics, ResidentEtsHashStoreVersion, ResidentEtsObjectCursor,
    VmIdentityDomain,
};

use crate::TableId;

fn with_ets_accounting<R>(accounting: &Option<AccountingContext>, f: impl FnOnce() -> R) -> R {
    match accounting {
        Some(context) => context.with_scope(f),
        None => dreamvm_alloc::with_current_category(AllocationCategory::Ets, f),
    }
}

/// Why a prepared selected ETS table mutation did not publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsSetCommitRejection {
    /// Another successful mutation advanced the table publication.
    StalePublication,
    /// A checked generation bound was exceeded.
    SystemLimit,
    /// The receipt did not belong to this table.
    Invariant,
}

struct ResidentEtsHashPublication {
    generation: u64,
    version: ResidentEtsHashStoreVersion,
}

pub(crate) struct ResidentEtsHashVersionTransition {
    snapshot: ResidentEtsHashTableSnapshot,
    transform: Option<dreamvm_term::ResidentEtsHashAnchorTransform>,
    replacement: Option<ResidentEtsHashStoreVersion>,
    source: Option<ResidentEtsHashStoreVersion>,
}

impl ResidentEtsHashVersionTransition {
    pub(crate) fn advance(
        &mut self,
        budget: usize,
    ) -> Result<bool, dreamvm_term::ResidentEtsSetStoreRejection> {
        let Some(transform) = self.transform.as_mut() else {
            return Ok(true);
        };
        if !with_ets_accounting(&self.snapshot.accounting, || transform.resume(budget))? {
            return Ok(false);
        }
        let transform = self
            .transform
            .take()
            .expect("completed transform retains its owner");
        let (replacement, source) = match transform.into_versions() {
            Ok(versions) => versions,
            Err(_) => unreachable!("completed transform returns its versions"),
        };
        self.replacement = Some(replacement);
        self.source = Some(source);
        Ok(true)
    }
}

/// One callback-free immutable snapshot of a selected hash-backed table.
#[must_use = "an ETS hash snapshot retains its exact publication"]
pub struct ResidentEtsHashTableSnapshot {
    table: TableId,
    generation: u64,
    version: ResidentEtsHashStoreVersion,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTableSnapshot {
    /// Open a fresh call-local physical head-slot cursor at zero through sixteen.
    /// Resume callers must qualify the current table before taking this snapshot.
    ///
    /// # Errors
    /// Returns malformed coordinate or typed source admission refusal.
    pub fn begin_slots(
        &self,
        slot: usize,
    ) -> Result<dreamvm_term::ResidentEtsHashSlotCursor, dreamvm_term::ResidentEtsSetStoreRejection>
    {
        self.version.begin_slots(slot)
    }

    pub(crate) fn fixed(&self) -> bool {
        self.version.retains_deleted_anchors()
    }
    pub(crate) fn clear_transform(
        &self,
    ) -> Result<
        dreamvm_term::ResidentEtsHashAnchorTransform,
        dreamvm_term::ResidentEtsSetStoreRejection,
    > {
        with_ets_accounting(&self.accounting, || {
            self.version
                .clone()
                .prepare_anchor_transform(true)
                .map_err(|(_, reason)| reason)
        })
    }
    /// Begin exact key-seat traversal, preserving deleted-anchor qualification.
    ///
    /// # Errors
    /// Returns typed storage admission refusal before traversal.
    pub fn begin_keys(
        &self,
    ) -> Result<dreamvm_term::ResidentEtsHashKeyCursor, dreamvm_term::ResidentEtsSetStoreRejection>
    {
        self.version.begin_keys()
    }

    pub(crate) fn fixation_replacement(
        &self,
        fixed: bool,
    ) -> Result<ResidentEtsHashVersionTransition, dreamvm_term::ResidentEtsSetStoreRejection> {
        let (transform, replacement) = with_ets_accounting(
            &self.accounting,
            || -> Result<_, dreamvm_term::ResidentEtsSetStoreRejection> {
                if fixed {
                    Ok((None, Some(self.version.prepare_fixed_version())))
                } else {
                    let transform = self
                        .version
                        .clone()
                        .prepare_anchor_transform(false)
                        .map_err(|(_, reason)| reason)?;
                    Ok((Some(transform), None))
                }
            },
        )?;
        Ok(ResidentEtsHashVersionTransition {
            snapshot: Self {
                table: self.table,
                generation: self.generation,
                version: self.version.clone(),
                accounting: self.accounting.clone(),
            },
            transform,
            replacement,
            source: None,
        })
    }

    /// Retain an unpublished successor from this exact table generation.
    /// Successive preparations preserve the original generation for one atomic
    /// list publication; no intermediate version becomes visible.
    ///
    /// # Errors
    ///
    /// Rejects a mutation from another table or publication generation.
    pub fn stage_mutation(
        &mut self,
        mutation: &ResidentEtsHashPreparedTableMutation,
    ) -> Result<(), ResidentEtsSetCommitRejection> {
        if mutation.table != self.table || mutation.base_generation != self.generation {
            return Err(ResidentEtsSetCommitRejection::Invariant);
        }
        self.version = mutation.replacement.clone();
        Ok(())
    }

    /// Exact table identity carried by this snapshot.
    #[must_use]
    pub const fn table(&self) -> TableId {
        self.table
    }

    /// Exact publication generation carried by this snapshot.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Number of exact keys in this snapshot.
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.version.key_count()
    }

    /// Number of retained objects in this snapshot.
    #[must_use]
    pub const fn object_count(&self) -> usize {
        self.version.object_count()
    }

    /// Backend-owned internal statistics for this exact immutable version.
    #[must_use]
    pub fn statistics(&self) -> ResidentEtsHashStatistics {
        self.version.statistics()
    }

    /// Begin a bounded traversal of every table object.
    ///
    /// # Errors
    ///
    /// Reports lower storage or checked-bound refusal while preparing the
    /// traversal cursor.
    pub fn begin_objects(
        &self,
        reverse: bool,
    ) -> Result<ResidentEtsHashSnapshot, dreamvm_term::ResidentEtsSetStoreRejection> {
        self.version.begin_snapshot(reverse)
    }

    /// Freeze one callback-free exact-hash route for bounded upper semantics.
    ///
    /// # Errors
    ///
    /// Reports lower storage, checked-bound, or route projection refusal.
    pub fn query(
        &self,
        exact_hash: u64,
    ) -> Result<ResidentEtsHashTableQueryRoute, dreamvm_term::ResidentEtsSetStoreRejection> {
        Ok(ResidentEtsHashTableQueryRoute {
            table: self.table,
            base_generation: self.generation,
            route: self.version.query(exact_hash)?,
            accounting: self.accounting.clone(),
        })
    }
}

/// One version-qualified callback-free hash route.
#[must_use = "an ETS hash route must be selected, mutated, or retired"]
pub struct ResidentEtsHashTableQueryRoute {
    table: TableId,
    base_generation: u64,
    route: ResidentEtsHashQueryRoute,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTableQueryRoute {
    /// Number of same-hash candidates requiring exact upper comparison.
    #[must_use]
    pub fn candidate_count(&self) -> usize {
        self.route.candidate_count()
    }

    /// Clone one candidate key into independent term-owned storage.
    ///
    /// # Errors
    ///
    /// Reports lower candidate projection, VM-qualified term validation,
    /// checked-bound, or storage refusal.
    pub fn candidate(
        &self,
        index: usize,
    ) -> Result<Option<ResidentEtsHashCandidate>, dreamvm_term::ResidentEtsSetStoreRejection> {
        self.route.candidate(index)
    }

    /// Select one exact candidate proven by the upper semantic engine.
    ///
    /// # Errors
    ///
    /// Rejects an invalid candidate index or lower route projection.
    pub fn select(
        self,
        index: usize,
    ) -> Result<ResidentEtsHashTableSelectedRoute, dreamvm_term::ResidentEtsSetStoreRejection> {
        Ok(ResidentEtsHashTableSelectedRoute {
            table: self.table,
            base_generation: self.base_generation,
            route: self.route.select(index)?,
            accounting: self.accounting,
        })
    }

    /// Prepare one absent exact-key insertion in proven collision order.
    ///
    /// # Errors
    ///
    /// Returns the lower mutation refusal with its exact source owners and
    /// table generation retained for retry.
    // Failure must return its move-only owners without allocating to report
    // allocation refusal; boxing this receipt would violate that contract.
    #[allow(clippy::result_large_err)]
    pub fn prepare_missing_insert(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
        collision_insertion: usize,
    ) -> Result<ResidentEtsHashPreparedTableMutation, ResidentEtsHashTablePrepareFailure> {
        let table = self.table;
        let base_generation = self.base_generation;
        let accounting = self.accounting;
        with_ets_accounting(&accounting, || {
            self.route
                .prepare_missing_insert(key, objects, collision_insertion)
                .map(|prepared| {
                    ResidentEtsHashPreparedTableMutation::from_mutation(
                        table,
                        base_generation,
                        prepared,
                    )
                })
                .map_err(|failure| ResidentEtsHashTablePrepareFailure {
                    table,
                    base_generation,
                    failure,
                    accounting: accounting.clone(),
                })
        })
    }
}

/// One version-qualified exact selected key.
#[must_use = "an ETS selected route must be read, mutated, or retired"]
pub struct ResidentEtsHashTableSelectedRoute {
    table: TableId,
    base_generation: u64,
    route: ResidentEtsHashSelectedRoute,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTableSelectedRoute {
    /// Clone a bounded cursor over the exact selected bucket.
    ///
    /// # Errors
    ///
    /// Reports lower cursor projection or storage refusal.
    pub fn objects(
        &self,
    ) -> Result<ResidentEtsObjectCursor, dreamvm_term::ResidentEtsSetStoreRejection> {
        self.route.objects()
    }

    /// Prepare one exact-key bucket replacement.
    ///
    /// # Errors
    ///
    /// Returns the lower mutation refusal retaining its exact source owners
    /// and table generation for retry.
    // Allocation refusal must return the source receipt without allocating.
    #[allow(clippy::result_large_err)]
    pub fn prepare_replace(
        self,
        key: OwnedTerm,
        objects: Vec<OwnedTerm>,
    ) -> Result<ResidentEtsHashPreparedTableMutation, ResidentEtsHashTablePrepareFailure> {
        let table = self.table;
        let base_generation = self.base_generation;
        let accounting = self.accounting;
        with_ets_accounting(&accounting, || {
            self.route
                .prepare_replace(key, objects)
                .map(|prepared| {
                    ResidentEtsHashPreparedTableMutation::from_mutation(
                        table,
                        base_generation,
                        prepared,
                    )
                })
                .map_err(|failure| ResidentEtsHashTablePrepareFailure {
                    table,
                    base_generation,
                    failure,
                    accounting: accounting.clone(),
                })
        })
    }

    /// Prepare removal of this exact key.
    ///
    /// # Errors
    ///
    /// Returns the lower removal refusal retaining the selected route and
    /// table generation for retry.
    pub fn prepare_remove(
        self,
    ) -> Result<ResidentEtsHashPreparedTableMutation, ResidentEtsHashTableRemovalFailure> {
        let table = self.table;
        let base_generation = self.base_generation;
        let accounting = self.accounting;
        with_ets_accounting(&accounting, || {
            self.route
                .prepare_remove()
                .map(|prepared| {
                    ResidentEtsHashPreparedTableMutation::from_removal(
                        table,
                        base_generation,
                        prepared,
                    )
                })
                .map_err(|failure| ResidentEtsHashTableRemovalFailure {
                    table,
                    base_generation,
                    failure,
                    accounting: accounting.clone(),
                })
        })
    }
}

/// Semantic result of one callback-free hash mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentEtsHashMutationKind {
    /// One key bucket was inserted or replaced.
    Put {
        /// Whether the exact key was absent.
        inserted: bool,
    },
    /// One exact key and all its objects were removed.
    Remove {
        /// Number of removed objects.
        removed_objects: usize,
    },
}

/// One allocation-complete version-qualified hash mutation.
#[must_use = "a prepared ETS hash mutation must publish or retire"]
pub struct ResidentEtsHashPreparedTableMutation {
    table: TableId,
    base_generation: u64,
    replacement: ResidentEtsHashStoreVersion,
    kind: ResidentEtsHashMutationKind,
}

impl ResidentEtsHashPreparedTableMutation {
    fn from_mutation(
        table: TableId,
        base_generation: u64,
        prepared: ResidentEtsHashPreparedMutation,
    ) -> Self {
        let inserted = prepared.inserted();
        Self {
            table,
            base_generation,
            replacement: prepared.into_version(),
            kind: ResidentEtsHashMutationKind::Put { inserted },
        }
    }

    fn from_removal(
        table: TableId,
        base_generation: u64,
        prepared: ResidentEtsHashPreparedRemoval,
    ) -> Self {
        let removed_objects = prepared.removed_objects();
        Self {
            table,
            base_generation,
            replacement: prepared.into_version(),
            kind: ResidentEtsHashMutationKind::Remove { removed_objects },
        }
    }

    /// Semantic result of this prepared mutation.
    #[must_use]
    pub const fn kind(&self) -> ResidentEtsHashMutationKind {
        self.kind
    }
}

/// Reversible hash preparation refusal retaining opaque lower input owners.
#[must_use = "a rejected ETS hash preparation retains its exact retry receipt"]
pub struct ResidentEtsHashTablePrepareFailure {
    table: TableId,
    base_generation: u64,
    failure: ResidentEtsHashMutationFailure,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTablePrepareFailure {
    /// Lower storage reason for the refusal.
    #[must_use]
    pub const fn rejection(&self) -> dreamvm_term::ResidentEtsSetStoreRejection {
        self.failure.rejection()
    }

    /// Retry with the exact opaque owners retained by the lower receipt.
    ///
    /// # Errors
    ///
    /// Returns another lower mutation refusal with the same retry ownership.
    // Reporting a refused retry must not allocate a box for its source owners.
    #[allow(clippy::result_large_err)]
    pub fn retry(
        self,
    ) -> Result<ResidentEtsHashPreparedTableMutation, ResidentEtsHashTablePrepareFailure> {
        let Self {
            table,
            base_generation,
            failure,
            accounting,
        } = self;
        with_ets_accounting(&accounting, || {
            failure
                .retry()
                .map(|prepared| {
                    ResidentEtsHashPreparedTableMutation::from_mutation(
                        table,
                        base_generation,
                        prepared,
                    )
                })
                .map_err(|failure| ResidentEtsHashTablePrepareFailure {
                    table,
                    base_generation,
                    failure,
                    accounting: accounting.clone(),
                })
        })
    }
}

/// Reversible exact-key removal refusal.
#[must_use = "a rejected ETS hash removal retains its exact selected route"]
pub struct ResidentEtsHashTableRemovalFailure {
    table: TableId,
    base_generation: u64,
    failure: ResidentEtsHashRemovalFailure,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTableRemovalFailure {
    /// Lower storage reason for the refusal.
    #[must_use]
    pub const fn rejection(&self) -> dreamvm_term::ResidentEtsSetStoreRejection {
        self.failure.rejection()
    }

    /// Retry without reconstructing the exact selected route.
    ///
    /// # Errors
    ///
    /// Returns another lower removal refusal retaining the selected route.
    pub fn retry(
        self,
    ) -> Result<ResidentEtsHashPreparedTableMutation, ResidentEtsHashTableRemovalFailure> {
        let Self {
            table,
            base_generation,
            failure,
            accounting,
        } = self;
        with_ets_accounting(&accounting, || {
            failure
                .retry()
                .map(|prepared| {
                    ResidentEtsHashPreparedTableMutation::from_removal(
                        table,
                        base_generation,
                        prepared,
                    )
                })
                .map_err(|failure| ResidentEtsHashTableRemovalFailure {
                    table,
                    base_generation,
                    failure,
                    accounting: accounting.clone(),
                })
        })
    }
}

/// One selected hash-backed ETS table publication.
pub struct ResidentEtsHashTable {
    table: TableId,
    publication: RwLock<ResidentEtsHashPublication>,
    accounting: Option<AccountingContext>,
}

impl ResidentEtsHashTable {
    /// Publish an empty version only against the exact observed generation.
    /// The displaced version remains owned by the caller for postlease cleanup.
    pub(crate) fn commit_clear(
        &self,
        snapshot: &ResidentEtsHashTableSnapshot,
        replacement: &mut Option<ResidentEtsHashStoreVersion>,
    ) -> Result<ResidentEtsHashStoreVersion, ResidentEtsSetCommitRejection> {
        if replacement.is_none() {
            return Err(ResidentEtsSetCommitRejection::Invariant);
        }
        let mut current = self
            .publication
            .write()
            .expect("selected ETS clear publication poisoned");
        if snapshot.table != self.table {
            return Err(ResidentEtsSetCommitRejection::Invariant);
        }
        if snapshot.generation != current.generation {
            return Err(ResidentEtsSetCommitRejection::StalePublication);
        }
        let generation = current
            .generation
            .checked_add(1)
            .ok_or(ResidentEtsSetCommitRejection::SystemLimit)?;
        let replacement = replacement
            .take()
            .expect("an uncommitted clear retains its empty version");
        let retired = core::mem::replace(&mut current.version, replacement);
        current.generation = generation;
        drop(current);
        Ok(retired)
    }

    pub(crate) fn commit_fixation_version(
        &self,
        prepared: &mut ResidentEtsHashVersionTransition,
    ) -> Result<ResidentEtsHashStoreVersion, ResidentEtsSetCommitRejection> {
        if prepared.transform.is_some() {
            return Err(ResidentEtsSetCommitRejection::Invariant);
        }
        self.commit_clear(&prepared.snapshot, &mut prepared.replacement)
    }

    /// Create one empty hash-backed table for an exact VM.
    #[must_use]
    pub fn new(table: TableId, vm: VmIdentityDomain) -> Self {
        dreamvm_alloc::with_current_category(AllocationCategory::Ets, || Self {
            table,
            accounting: dreamvm_alloc::capture_context(),
            publication: RwLock::new(ResidentEtsHashPublication {
                generation: 0,
                version: ResidentEtsHashStoreVersion::new(vm),
            }),
        })
    }

    /// Read the current count without retaining a snapshot capability.
    ///
    /// # Panics
    /// Panics if an earlier writer poisoned the publication lock.
    pub(crate) fn object_count(&self) -> usize {
        self.publication
            .read()
            .expect("selected ETS hash publication poisoned")
            .version
            .object_count()
    }

    /// Read the count only if the publication lock is free and unpoisoned.
    pub(crate) fn try_object_count(&self) -> Option<usize> {
        Some(self.publication.try_read().ok()?.version.object_count())
    }

    /// Retain one immutable current version.
    ///
    /// # Panics
    ///
    /// Panics if an earlier writer poisoned the publication lock.
    pub fn snapshot(&self) -> ResidentEtsHashTableSnapshot {
        let current = self
            .publication
            .read()
            .expect("selected ETS hash publication poisoned");
        ResidentEtsHashTableSnapshot {
            table: self.table,
            generation: current.generation,
            version: current.version.clone(),
            accounting: self.accounting.clone(),
        }
    }

    /// Probe exact-hash candidates under a short read guard without cloning
    /// `Arc` version or accounting handles.
    #[doc(hidden)]
    pub fn with_borrowed_candidates<R>(
        &self,
        exact_hash: u64,
        f: impl FnOnce(dreamvm_term::ResidentEtsHashBorrowedCandidates<'_>) -> R,
    ) -> Result<R, dreamvm_term::ResidentEtsSetStoreRejection> {
        let current = self
            .publication
            .read()
            .expect("selected ETS hash publication poisoned");
        let candidates = current.version.borrowed_candidates(exact_hash)?;
        Ok(f(candidates))
    }

    /// Retain the current version only when its publication lock is free.
    ///
    /// Crashdump capture uses this path from a panic hook, where waiting for
    /// a scheduler holding the lock could deadlock the faulting thread.
    #[must_use]
    pub fn try_snapshot(&self) -> Option<ResidentEtsHashTableSnapshot> {
        let current = self.publication.try_read().ok()?;
        Some(ResidentEtsHashTableSnapshot {
            table: self.table,
            generation: current.generation,
            version: current.version.clone(),
            accounting: self.accounting.clone(),
        })
    }

    /// Publish one allocation-complete mutation after generation validation.
    ///
    /// # Errors
    ///
    /// Returns the whole unpublished mutation for a foreign table, stale
    /// generation, or publication-generation overflow.
    ///
    /// # Panics
    ///
    /// Panics if an earlier writer poisoned the publication lock.
    pub fn commit(
        &self,
        mutation: ResidentEtsHashPreparedTableMutation,
    ) -> Result<ResidentEtsHashCommitOutcome, ResidentEtsHashCommitFailure> {
        let (outcome, retired) = self.commit_retaining_version(mutation)?;
        drop(retired);
        Ok(outcome)
    }

    /// Publish an allocation-complete mutation and return its displaced version.
    /// The caller must retire that version after releasing its resident lease.
    ///
    /// # Errors
    /// Returns the intact mutation for a foreign table, stale generation, or
    /// exhausted publication generation, without changing the table.
    ///
    /// # Panics
    /// Panics if the publication lock is poisoned.
    pub fn commit_retaining_version(
        &self,
        mutation: ResidentEtsHashPreparedTableMutation,
    ) -> Result<
        (
            ResidentEtsHashCommitOutcome,
            dreamvm_term::ResidentEtsHashStoreVersion,
        ),
        ResidentEtsHashCommitFailure,
    > {
        let mut current = self
            .publication
            .write()
            .expect("selected ETS hash publication poisoned");
        if mutation.table != self.table {
            return Err(ResidentEtsHashCommitFailure {
                mutation,
                rejection: ResidentEtsSetCommitRejection::Invariant,
            });
        }
        if mutation.base_generation != current.generation {
            return Err(ResidentEtsHashCommitFailure {
                mutation,
                rejection: ResidentEtsSetCommitRejection::StalePublication,
            });
        }
        let Some(next_generation) = current.generation.checked_add(1) else {
            return Err(ResidentEtsHashCommitFailure {
                mutation,
                rejection: ResidentEtsSetCommitRejection::SystemLimit,
            });
        };
        let ResidentEtsHashPreparedTableMutation {
            replacement, kind, ..
        } = mutation;
        let retired = core::mem::replace(&mut current.version, replacement);
        current.generation = next_generation;
        drop(current);
        Ok((
            ResidentEtsHashCommitOutcome {
                generation: next_generation,
                kind,
            },
            retired,
        ))
    }
}

/// Successful publication of one selected hash-table mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResidentEtsHashCommitOutcome {
    /// New exact publication generation.
    pub generation: u64,
    /// Semantic result of the mutation.
    pub kind: ResidentEtsHashMutationKind,
}

/// Failed publication retaining the complete unpublished mutation.
#[must_use = "a failed ETS hash commit retains its prepared mutation"]
pub struct ResidentEtsHashCommitFailure {
    mutation: ResidentEtsHashPreparedTableMutation,
    rejection: ResidentEtsSetCommitRejection,
}

impl ResidentEtsHashCommitFailure {
    /// Consume the failure into its exact mutation and reason.
    pub fn into_parts(
        self,
    ) -> (
        ResidentEtsHashPreparedTableMutation,
        ResidentEtsSetCommitRejection,
    ) {
        (self.mutation, self.rejection)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ResidentEtsHashSnapshotStep;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    fn insert_object(table: &ResidentEtsHashTable, hash: u64, key: i64, object: i64) {
        let route = table.snapshot().query(hash).unwrap();
        assert_eq!(route.candidate_count(), 0);
        let mutation = route
            .prepare_missing_insert(small(key), vec![small(object)], 0)
            .unwrap_or_else(|_| panic!("missing hash object prepares"));
        table
            .commit(mutation)
            .unwrap_or_else(|_| panic!("hash object publishes"));
    }

    #[test]
    fn hash_publication_retires_resources_after_unlocking() {
        use dreamvm_term::{
            ErasedResource, PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase,
            RegionSetOwner, ResourceRef, TermBuildRootMap, VmIdentityRuntimeOwner,
        };
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        struct Reenter {
            table: std::sync::Weak<ResidentEtsHashTable>,
            retired: Arc<AtomicBool>,
        }
        impl ErasedResource for Reenter {
            fn is_closed(&self) -> bool {
                false
            }
            fn force_close(&self) {}
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }
        impl Drop for Reenter {
            fn drop(&mut self) {
                let table = self.table.upgrade().expect("table remains alive");
                let snapshot = table
                    .try_snapshot()
                    .expect("retirement releases publication lock");
                assert_eq!(snapshot.object_count(), 0);
                self.retired.store(true, Ordering::SeqCst);
            }
        }
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let table = Arc::new(ResidentEtsHashTable::new(TableId(19), vm));
        let retired = Arc::new(AtomicBool::new(false));
        let resource = ResourceRef::from_erased(
            Arc::new(Reenter {
                table: Arc::downgrade(&table),
                retired: retired.clone(),
            }),
            "PublicationReentry",
        );
        let atoms = dreamvm_atom_table::AtomTable::new(16);
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let root = builder.resource(resource)?;
            builder.select_result(root)
        })
        .unwrap()
        .prepare_same_vm_process_term_build(
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
        )
        .unwrap();
        let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
        let root = heap
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .unwrap();
        let mut detach_retirement = None;
        let detached = heap.detach_term(&lease, root.exported_root, &mut detach_retirement);
        drop(heap);
        if let Some(cancellation) = detach_retirement.take() {
            cancellation
                .retire()
                .expect("ETS fixture cancellation retires after owner drop");
        }
        let object = detached.result.unwrap().into_owned().unwrap();
        let insert = table
            .snapshot()
            .query(23)
            .unwrap()
            .prepare_missing_insert(small(1), vec![object], 0)
            .unwrap_or_else(|_| panic!("resource insertion prepares"));
        table
            .commit(insert)
            .unwrap_or_else(|_| panic!("resource insertion publishes"));
        let remove = table
            .snapshot()
            .query(23)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
            .unwrap_or_else(|_| panic!("resource removal prepares"));
        table
            .commit(remove)
            .unwrap_or_else(|_| panic!("resource removal publishes"));
        assert!(retired.load(Ordering::SeqCst));
    }

    #[test]
    fn exact_bucket_remove_is_unpublished_and_requeries_after_stale_commit() {
        let table = ResidentEtsHashTable::new(TableId(9), VmIdentityDomain::new());
        let insert = table
            .snapshot()
            .query(0x21)
            .unwrap()
            .prepare_missing_insert(small(1), vec![small(10), small(11)], 0)
            .unwrap_or_else(|_| panic!("bag bucket prepares"));
        table
            .commit(insert)
            .unwrap_or_else(|_| panic!("bag bucket publishes"));

        let stale_remove = table
            .snapshot()
            .query(0x21)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
            .unwrap_or_else(|_| panic!("exact removal prepares"));
        assert_eq!(table.snapshot().key_count(), 1);
        assert_eq!(table.snapshot().object_count(), 2);

        insert_object(&table, 0x22, 2, 20);
        let (_stale_remove, rejection) = table.commit(stale_remove).unwrap_err().into_parts();
        assert_eq!(rejection, ResidentEtsSetCommitRejection::StalePublication);
        assert_eq!(table.snapshot().key_count(), 2);
        assert_eq!(table.snapshot().object_count(), 3);

        let remove = table
            .snapshot()
            .query(0x21)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
            .unwrap_or_else(|_| panic!("rederived exact removal prepares"));
        let outcome = table
            .commit(remove)
            .unwrap_or_else(|_| panic!("rederived exact removal publishes"));
        assert_eq!(
            outcome.kind,
            ResidentEtsHashMutationKind::Remove { removed_objects: 2 }
        );
        assert_eq!(table.snapshot().key_count(), 1);
        assert_eq!(table.snapshot().object_count(), 1);
    }

    #[test]
    fn foldl_sums_all_values() {
        let table = ResidentEtsHashTable::new(TableId(13), VmIdentityDomain::new());
        insert_object(&table, 1, 1, 10);
        insert_object(&table, 2, 2, 20);
        insert_object(&table, 3, 3, 30);
        let snapshot = table.snapshot();
        let mut cursor = snapshot.begin_objects(false).unwrap();
        let mut sum = 0;
        loop {
            match cursor.advance(1).unwrap() {
                ResidentEtsHashSnapshotStep::Object { object, .. } => {
                    sum += object.as_portable_small().unwrap()
                }
                ResidentEtsHashSnapshotStep::Pending { .. } => {}
                ResidentEtsHashSnapshotStep::End { .. } => break,
            }
        }
        assert_eq!(sum, 60);
    }

    #[test]
    fn foldl_threads_real_ctx_to_fold_fun() {
        struct Recorder {
            touches: usize,
            accumulator: i64,
        }

        let table = ResidentEtsHashTable::new(TableId(14), VmIdentityDomain::new());
        insert_object(&table, 1, 1, 10);
        insert_object(&table, 2, 2, 20);
        let snapshot = table.snapshot();
        let mut cursor = snapshot.begin_objects(false).unwrap();
        let mut recorder = Recorder {
            touches: 0,
            accumulator: 0,
        };
        loop {
            match cursor.advance(1).unwrap() {
                ResidentEtsHashSnapshotStep::Object { object, .. } => {
                    recorder.touches += 1;
                    recorder.accumulator += object.as_portable_small().unwrap();
                }
                ResidentEtsHashSnapshotStep::Pending { .. } => {}
                ResidentEtsHashSnapshotStep::End { .. } => break,
            }
        }
        assert_eq!(recorder.touches, 2);
        assert_eq!(recorder.accumulator, 30);
    }
}
