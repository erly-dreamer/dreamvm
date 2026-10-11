//! One atomic per-VM callable-module publication owner.
//!
//! Dispatch owners, callable exports, trace enumeration, and active/staged ETF
//! export entries are fields of one immutable snapshot. Every reader loads that
//! same snapshot through either [`ModuleRegistry`] or its narrow
//! [`dreamvm_bif_traits::ExportLookup`] projection. A code publication prepares
//! every replacement field first, then exposes the complete generation with one
//! `ArcSwap` store.

use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard};

use arc_swap::ArcSwap;
use dreamvm_bif_traits::ExportLookup;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::DreamModule;
use dreamvm_term::{AtomIndex, VmIdentityDomain};
use erly_symbols::Atom;

type ExportEntry = (Atom, Atom, u32);
pub(crate) type DispatchTable = dreamvm_interp::ModuleDispatchTable;

const MODULE_ENTRY_SHARD_COUNT: usize = 64;
const MODULE_ENTRY_LEAF_COUNT: usize = 64;

/// Immutable export/function/ETF entries grouped by owning module hash.
///
/// Snapshot clones share every leaf. An update copies only leaves touched by
/// the affected modules or entries, while keeping the complete set view in the
/// sole publication snapshot.
#[derive(Clone)]
struct ModuleEntrySet {
    buckets: [Option<triomphe::Arc<ModuleEntryShard>>; MODULE_ENTRY_SHARD_COUNT],
    len: usize,
}

/// One lazily allocated directory of entry leaves.
///
/// The two fixed directory levels bound the number of entry records copied by
/// one small publication without allocating an empty 4096-leaf table in each
/// snapshot. Existing readers retain the exact old directory and leaf owners.
#[derive(Clone)]
struct ModuleEntryShard {
    leaves: [Option<triomphe::Arc<HashSet<ExportEntry>>>; MODULE_ENTRY_LEAF_COUNT],
    len: usize,
}

impl Default for ModuleEntryShard {
    fn default() -> Self {
        Self {
            leaves: std::array::from_fn(|_| None),
            len: 0,
        }
    }
}

struct ModuleEntryShardChange {
    shard: usize,
    changed_leaves: [bool; MODULE_ENTRY_LEAF_COUNT],
    added_counts: [usize; MODULE_ENTRY_LEAF_COUNT],
}

struct LocatedModuleEntry<'a> {
    shard: usize,
    leaf: usize,
    entry: &'a ExportEntry,
}

impl ModuleEntryShardChange {
    fn new(shard: usize) -> Self {
        Self {
            shard,
            changed_leaves: [false; MODULE_ENTRY_LEAF_COUNT],
            added_counts: [0; MODULE_ENTRY_LEAF_COUNT],
        }
    }
}

impl Default for ModuleEntrySet {
    fn default() -> Self {
        Self {
            buckets: std::array::from_fn(|_| None),
            len: 0,
        }
    }
}

impl ModuleEntrySet {
    fn contains(&self, entry: &ExportEntry) -> bool {
        let (shard, leaf) = entry_shards(&entry.0);
        self.buckets[shard]
            .as_deref()
            .and_then(|shard| shard.leaves[leaf].as_deref())
            .is_some_and(|bucket| bucket.contains(entry))
    }

    fn len(&self) -> usize {
        self.len
    }

    fn iter(&self) -> impl Iterator<Item = &ExportEntry> {
        self.buckets
            .iter()
            .filter_map(Option::as_deref)
            .flat_map(|shard| {
                shard
                    .leaves
                    .iter()
                    .filter_map(Option::as_deref)
                    .flat_map(|bucket| bucket.iter())
            })
    }

    /// Prepare a union/replacement successor without changing this owner.
    fn try_update(
        &self,
        removed_modules: &[Atom],
        additions: &[ExportEntry],
        included: &[&Self],
        excluded: Option<&Self>,
    ) -> Result<Self, ()> {
        let mut changes = Vec::new();
        let mut change_indices = [usize::MAX; MODULE_ENTRY_SHARD_COUNT];
        for module in removed_modules {
            Self::mark_changed_leaf(&mut changes, &mut change_indices, module, false)?;
        }
        let mut located_additions = Vec::new();
        located_additions
            .try_reserve_exact(additions.len())
            .map_err(|_| ())?;
        for entry in additions {
            if excluded.is_some_and(|set| set.contains(entry)) {
                continue;
            }
            let (shard, leaf) = entry_shards(&entry.0);
            located_additions.push(LocatedModuleEntry { shard, leaf, entry });
            if !self.contains(entry) || removed_modules.iter().any(|module| module == &entry.0) {
                Self::mark_changed_leaf(&mut changes, &mut change_indices, &entry.0, true)?;
            }
        }
        located_additions.sort_unstable_by_key(|addition| (addition.shard, addition.leaf));
        for set in included {
            for shard in set.buckets.iter().filter_map(Option::as_deref) {
                for leaf in shard.leaves.iter().filter_map(Option::as_deref) {
                    for entry in leaf {
                        if !self.contains(entry) {
                            Self::mark_changed_leaf(
                                &mut changes,
                                &mut change_indices,
                                &entry.0,
                                true,
                            )?;
                        }
                    }
                }
            }
        }

        let mut next = self.clone();
        for change in &changes {
            let current_shard = self.buckets[change.shard].as_deref();
            let mut next_shard = current_shard.cloned().unwrap_or_default();
            for leaf_index in 0..MODULE_ENTRY_LEAF_COUNT {
                if !change.changed_leaves[leaf_index] {
                    continue;
                }
                let current = current_shard.and_then(|shard| shard.leaves[leaf_index].as_deref());
                let old_len = current.map_or(0, HashSet::len);
                let capacity = old_len
                    .checked_add(change.added_counts[leaf_index])
                    .ok_or(())?;
                let mut bucket = HashSet::new();
                bucket.try_reserve(capacity).map_err(|_| ())?;
                if let Some(current) = current {
                    bucket.extend(
                        current
                            .iter()
                            .filter(|entry| {
                                !removed_modules.iter().any(|module| module == &entry.0)
                            })
                            .cloned(),
                    );
                }
                for set in included {
                    if let Some(source) = set.buckets[change.shard]
                        .as_deref()
                        .and_then(|shard| shard.leaves[leaf_index].as_deref())
                    {
                        bucket.extend(source.iter().cloned());
                    }
                }
                let location = (change.shard, leaf_index);
                let addition_start = located_additions
                    .partition_point(|addition| (addition.shard, addition.leaf) < location);
                let addition_end = located_additions[addition_start..]
                    .partition_point(|addition| (addition.shard, addition.leaf) == location)
                    + addition_start;
                bucket.extend(
                    located_additions[addition_start..addition_end]
                        .iter()
                        .map(|addition| addition.entry.clone()),
                );
                next_shard.len = next_shard
                    .len
                    .checked_sub(old_len)
                    .and_then(|len| len.checked_add(bucket.len()))
                    .ok_or(())?;
                next.len = next
                    .len
                    .checked_sub(old_len)
                    .and_then(|len| len.checked_add(bucket.len()))
                    .ok_or(())?;
                next_shard.leaves[leaf_index] = if bucket.is_empty() {
                    None
                } else {
                    Some(triomphe::Arc::try_new(bucket).map_err(|_| ())?)
                };
            }
            next.buckets[change.shard] = if next_shard.len == 0 {
                None
            } else {
                Some(triomphe::Arc::try_new(next_shard).map_err(|_| ())?)
            };
        }
        Ok(next)
    }

    fn mark_changed_leaf(
        changes: &mut Vec<ModuleEntryShardChange>,
        change_indices: &mut [usize; MODULE_ENTRY_SHARD_COUNT],
        module: &Atom,
        added: bool,
    ) -> Result<(), ()> {
        let (shard, leaf) = entry_shards(module);
        let index = if change_indices[shard] == usize::MAX {
            changes.try_reserve(1).map_err(|_| ())?;
            let index = changes.len();
            changes.push(ModuleEntryShardChange::new(shard));
            change_indices[shard] = index;
            index
        } else {
            change_indices[shard]
        };
        let change = &mut changes[index];
        change.changed_leaves[leaf] = true;
        if added {
            change.added_counts[leaf] = change.added_counts[leaf].checked_add(1).ok_or(())?;
        }
        Ok(())
    }

    /// Remove one module while retaining the existing delete allocation
    /// contract, which has no recoverable storage-error result.
    fn without_module(&self, module: &Atom) -> Self {
        let (shard, leaf) = entry_shards(module);
        let Some(current_shard) = self.buckets[shard].as_deref() else {
            return self.clone();
        };
        let Some(current) = current_shard.leaves[leaf].as_deref() else {
            return self.clone();
        };
        let mut bucket = (*current).clone();
        let before = bucket.len();
        bucket.retain(|(owner, _, _)| owner != module);
        if bucket.len() == before {
            return self.clone();
        }
        let mut next = self.clone();
        next.len -= before - bucket.len();
        let mut next_shard = current_shard.clone();
        next_shard.len -= before - bucket.len();
        next_shard.leaves[leaf] = if bucket.is_empty() {
            None
        } else {
            Some(triomphe::Arc::new(bucket))
        };
        next.buckets[shard] = if next_shard.len == 0 {
            None
        } else {
            Some(triomphe::Arc::new(next_shard))
        };
        next
    }
}

fn entry_shards(module: &Atom) -> (usize, usize) {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    module.hash(&mut hasher);
    let hash = hasher.finish();
    (
        hash as usize & (MODULE_ENTRY_SHARD_COUNT - 1),
        (hash >> MODULE_ENTRY_SHARD_COUNT.trailing_zeros()) as usize
            & (MODULE_ENTRY_LEAF_COUNT - 1),
    )
}

#[cfg(test)]
mod entry_set_tests {
    use super::{ExportEntry, ModuleEntrySet};
    use erly_symbols::Atom;

    fn entry(module: &'static str, function: &'static str, arity: u32) -> ExportEntry {
        (Atom::known(module), Atom::known(function), arity)
    }

    #[test]
    fn replacement_preserves_old_readers_and_sibling_entries() {
        let module = Atom::known("publication_test_a");
        let (shard, leaf) = super::entry_shards(&module);
        let sibling_module = (0..4096)
            .map(|index| Atom::known(&format!("publication_test_sibling_{index}")))
            .find(|candidate| {
                let (candidate_shard, candidate_leaf) = super::entry_shards(candidate);
                candidate_shard == shard && candidate_leaf != leaf
            })
            .expect("a sibling leaf exists in the same shard");
        let old_entry = (module.clone(), Atom::known("old"), 0);
        let sibling = (sibling_module, Atom::known("run"), 1);
        let new_entry = (module.clone(), Atom::known("new"), 0);
        let original = ModuleEntrySet::default()
            .try_update(&[], &[old_entry.clone(), sibling.clone()], &[], None)
            .expect("initial entry set fits");

        let replacement = original
            .try_update(
                std::slice::from_ref(&old_entry.0),
                std::slice::from_ref(&new_entry),
                &[],
                None,
            )
            .expect("module replacement fits");

        assert!(original.contains(&old_entry));
        assert!(!original.contains(&new_entry));
        assert!(!replacement.contains(&old_entry));
        assert!(replacement.contains(&new_entry));
        assert!(replacement.contains(&sibling));
        assert_eq!(replacement.len(), 2);
        assert_eq!(replacement.iter().count(), 2);
    }

    #[test]
    fn included_entries_promote_without_duplicating_excluded_entries() {
        let active_entry = entry("publication_test_active", "run", 1);
        let staged_entry = entry("publication_test_staged", "run", 1);
        let active = ModuleEntrySet::default()
            .try_update(&[], std::slice::from_ref(&active_entry), &[], None)
            .expect("active entry fits");
        let staged = ModuleEntrySet::default()
            .try_update(
                &[],
                &[active_entry.clone(), staged_entry.clone()],
                &[],
                None,
            )
            .expect("staged entries fit");

        let promoted = active
            .try_update(
                &[],
                &[active_entry.clone(), staged_entry.clone()],
                &[&staged],
                Some(&active),
            )
            .expect("promotion fits");

        assert!(promoted.contains(&active_entry));
        assert!(promoted.contains(&staged_entry));
        assert_eq!(promoted.len(), 2);
        assert_eq!(promoted.iter().count(), 2);
    }

    #[test]
    fn removing_last_leaf_entry_reclaims_its_directory() {
        let removed = entry("publication_test_remove", "run", 0);
        let original = ModuleEntrySet::default()
            .try_update(&[], std::slice::from_ref(&removed), &[], None)
            .expect("initial entry set fits");

        let next = original.without_module(&removed.0);

        assert!(original.contains(&removed));
        assert!(!next.contains(&removed));
        assert_eq!(next.len(), 0);
        let (shard, _) = super::entry_shards(&removed.0);
        assert!(next.buckets[shard].is_none());
    }
}

fn module_entries(module: &Atom, entries: &[(Atom, u32)]) -> Vec<ExportEntry> {
    let mut result = Vec::new();
    result
        .try_reserve_exact(entries.len())
        .unwrap_or_else(|_| panic!("module entry storage allocation failed"));
    result.extend(
        entries
            .iter()
            .map(|(function, arity)| (module.clone(), function.clone(), *arity)),
    );
    result
}

#[cfg(test)]
std::thread_local! {
    static REJECT_NEXT_MODULE_REGISTRATION_PREPARATION: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn reject_next_module_registration_preparation() {
    REJECT_NEXT_MODULE_REGISTRATION_PREPARATION.with(|reject| {
        assert!(
            !reject.replace(true),
            "one test rejection may be armed at a time"
        );
    });
}

/// Detached metadata for one dispatchable generation.
pub(crate) struct DispatchModuleObservation {
    pub(crate) name: Atom,
    pub(crate) instruction_count: usize,
}

/// One coherently acquired dispatch table.
pub(crate) struct CurrentDispatchSnapshot {
    pub(crate) dispatch: Arc<DispatchTable>,
}

/// A dispatch publication named an activated owner from another VM.
#[derive(Debug, thiserror::Error)]
#[error("activated module {module} belongs to another VM")]
pub(crate) struct ForeignDispatchModule {
    pub(crate) module: Atom,
}

/// A complete dispatch publication could not be prepared before visibility.
pub(crate) enum ModuleRegistrationBatchPreparationError {
    /// One activated owner belongs to another VM.
    Foreign(ForeignDispatchModule),
    /// Exact successor-snapshot storage could not be reserved.
    Storage,
}

/// Allocation-complete successor retained behind the sole registry writer.
///
/// The guard prevents another registration from invalidating the snapshot
/// between preparation and the joined CodeServer commit. Consuming this value
/// performs only the atomic snapshot store and cache-epoch increment.
pub(crate) struct PreparedModuleRegistrationBatch<'a> {
    owner: &'a ModulePublicationOwner,
    _writer: MutexGuard<'a, ()>,
    next: Arc<ModulePublicationSnapshot>,
    trace: dreamvm_bif_erlang::trace::PreparedSelectedModuleTracePublication<'a>,
}

impl PreparedModuleRegistrationBatch<'_> {
    /// Publish the allocation-complete snapshot and return its exact dispatch.
    pub(crate) fn commit(
        self,
    ) -> (
        CurrentDispatchSnapshot,
        dreamvm_bif_erlang::trace::SelectedModuleTraceRetirement,
    ) {
        let Self {
            owner,
            _writer,
            next,
            trace,
        } = self;
        let dispatch = Arc::clone(&next.dispatch);
        let retirement = trace.commit(|| {
            owner.current.store(next);
            owner.code_load_epoch.bump();
        });
        drop(_writer);
        (CurrentDispatchSnapshot { dispatch }, retirement)
    }
}

#[derive(Clone, Default)]
struct ModulePublicationSnapshot {
    generation: u64,
    dispatch: Arc<DispatchTable>,
    exports: ModuleEntrySet,
    all_functions: ModuleEntrySet,
    etf_active: ModuleEntrySet,
    etf_staged: ModuleEntrySet,
}

struct ModulePublicationOwner {
    accounting: dreamvm_alloc::AccountingContext,
    vm: VmIdentityDomain,
    registries: Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>,
    current: ArcSwap<ModulePublicationSnapshot>,
    writer: Mutex<()>,
    code_load_epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
}

impl ModulePublicationOwner {
    fn load(&self) -> Arc<ModulePublicationSnapshot> {
        self.current.load_full()
    }

    fn mutate_non_code(&self, mutate: impl FnOnce(&mut ModulePublicationSnapshot)) {
        self.accounting.with_scope(|| {
            let _writer = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.load();
            let mut next = (*current).clone();
            mutate(&mut next);
            self.current.store(Arc::new(next));
        })
    }

    fn publish_code(&self, mut next: ModulePublicationSnapshot) {
        self.accounting.with_scope(|| {
            next.generation = next
                .generation
                .checked_add(1)
                .expect("module publication generation exhausted");
            // Publish the complete generation first. The release epoch bump then
            // invalidates interpreter and generated-code caches, matching the
            // established install-before-invalidate contract. No observer can see
            // the new epoch while the old snapshot remains current.
            self.current.store(Arc::new(next));
            self.code_load_epoch.bump();
        })
    }
}

struct ModuleRegistryExportLookup {
    owner: Arc<ModulePublicationOwner>,
}

impl ExportLookup for ModuleRegistryExportLookup {
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.owner
            .load()
            .exports
            .contains(&(module.clone(), function.clone(), arity))
    }

    fn is_etf_export_entry_active(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.owner
            .load()
            .etf_active
            .contains(&(module.clone(), function.clone(), arity))
    }

    fn stage_etf_export_entries(&self, entries: &[ExportEntry]) {
        self.owner.accounting.with_scope(|| {
            let _writer = self
                .owner
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.owner.load();
            // Repeated ETF decoding can admit an already active or staged export.
            // Qualify the no-op under the publication writer before copying the
            // complete snapshot; a concurrent code-index flip cannot change it.
            if entries.iter().all(|entry| {
                current.etf_active.contains(entry) || current.etf_staged.contains(entry)
            }) {
                return;
            }
            let mut next = (*current).clone();
            next.etf_staged = current
                .etf_staged
                .try_update(&[], entries, &[], Some(&current.etf_active))
                .unwrap_or_else(|_| panic!("ETF staged-entry storage allocation failed"));
            self.owner.current.store(Arc::new(next));
        })
    }

    fn commit_etf_export_entries(&self, entries: &[ExportEntry]) {
        self.owner.mutate_non_code(|next| {
            next.etf_active = next
                .etf_active
                .try_update(&[], entries, &[&next.etf_staged], None)
                .unwrap_or_else(|_| panic!("ETF active-entry storage allocation failed"));
            next.etf_staged = ModuleEntrySet::default();
        });
    }

    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]) {
        let additions = module_entries(module, exports);
        let replaced = [module.clone()];
        self.owner.mutate_non_code(|next| {
            next.exports = next
                .exports
                .try_update(&replaced, &additions, &[], None)
                .unwrap_or_else(|_| panic!("module export storage allocation failed"));
        });
    }

    fn register_module_functions(&self, module: &Atom, functions: &[(Atom, u32)]) {
        dreamvm_bif_erlang::trace::forget_module_breakpoints_on(
            &self.owner.registries,
            module.as_str(),
        );
        let additions = module_entries(module, functions);
        let replaced = [module.clone()];
        self.owner.mutate_non_code(|next| {
            next.all_functions = next
                .all_functions
                .try_update(&replaced, &additions, &[], None)
                .unwrap_or_else(|_| panic!("module function storage allocation failed"));
        });
    }

    fn unregister_module(&self, module: &Atom) {
        let removed = [module.clone()];
        self.owner.mutate_non_code(|next| {
            next.exports = next
                .exports
                .try_update(&removed, &[], &[], None)
                .unwrap_or_else(|_| panic!("module export storage allocation failed"));
            next.all_functions = next
                .all_functions
                .try_update(&removed, &[], &[], None)
                .unwrap_or_else(|_| panic!("module function storage allocation failed"));
        });
    }

    fn matching_trace_functions(
        &self,
        module: Option<&Atom>,
        function: Option<&Atom>,
        arity: Option<u32>,
        include_locals: bool,
        charge: &mut dyn FnMut(usize),
    ) -> Result<Vec<(Atom, Atom, u32)>, dreamvm_bif_traits::TraceFunctionSnapshotRejection> {
        let _accounting = self.owner.accounting.enter();
        // The canonical code publisher prunes trace state while holding this
        // writer, then swaps its callable snapshot before releasing it.
        let _writer = self
            .owner
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = self.owner.load();
        let entries = if include_locals {
            &current.all_functions
        } else {
            &current.exports
        };
        let matches = |(m, f, a): &&ExportEntry| {
            module.is_none_or(|wanted| *m == *wanted)
                && function.is_none_or(|wanted| *f == *wanted)
                && arity.is_none_or(|wanted| *a == wanted)
        };
        charge(
            entries
                .len()
                .saturating_mul(2usize.saturating_add(core::mem::size_of::<ExportEntry>())),
        );
        let count = entries.iter().filter(matches).count();
        let mut result = Vec::new();
        result
            .try_reserve_exact(count)
            .map_err(|_| dreamvm_bif_traits::TraceFunctionSnapshotRejection::Allocation)?;
        result.extend(entries.iter().filter(matches).cloned());
        Ok(result)
    }

    fn count_matching_functions(
        &self,
        module: Option<&Atom>,
        function: Option<&Atom>,
        arity: Option<u32>,
        include_locals: bool,
    ) -> usize {
        let current = self.owner.load();
        let entries = if include_locals {
            &current.all_functions
        } else {
            &current.exports
        };
        entries
            .iter()
            .filter(|(candidate_module, candidate_function, candidate_arity)| {
                module.is_none_or(|wanted| candidate_module == wanted)
                    && function.is_none_or(|wanted| candidate_function == wanted)
                    && arity.is_none_or(|wanted| *candidate_arity == wanted)
            })
            .count()
    }
}

/// The per-VM atomic dispatch, export, and ETF publication owner.
pub(crate) struct ModuleRegistry {
    owner: Arc<ModulePublicationOwner>,
}

impl ModuleRegistry {
    /// Build an empty registry bound to one exact VM and cache epoch.
    pub(crate) fn new(
        vm: VmIdentityDomain,
        registries: Arc<dreamvm_bif_erlang::vm_registries::VmRegistries>,
        code_load_epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
    ) -> Self {
        let accounting = registries
            .memory_accounting
            .context(dreamvm_alloc::AllocationCategory::Code);
        accounting.with_scope(|| Self {
            owner: Arc::new(ModulePublicationOwner {
                accounting: accounting.clone(),
                vm,
                registries,
                current: ArcSwap::from_pointee(ModulePublicationSnapshot::default()),
                writer: Mutex::new(()),
                code_load_epoch,
            }),
        })
    }

    /// Create the resident-independent observation view of this exact owner.
    pub(crate) fn export_lookup(&self) -> Arc<dyn ExportLookup> {
        let _accounting = self.owner.accounting.enter();
        Arc::new(ModuleRegistryExportLookup {
            owner: Arc::clone(&self.owner),
        })
    }

    /// Clone the VM-owned code-cache invalidation epoch.
    pub(crate) fn code_load_epoch(&self) -> Arc<dreamvm_interp::CodeLoadEpoch> {
        Arc::clone(&self.owner.code_load_epoch)
    }

    /// Acquire one execution snapshot for an interpreter slot.
    pub(crate) fn acquire_current_dispatch_snapshot(&self) -> CurrentDispatchSnapshot {
        let current = self.owner.load();
        CurrentDispatchSnapshot {
            dispatch: Arc::clone(&current.dispatch),
        }
    }

    /// Acquire the exact current dispatch owner for one module.
    pub(crate) fn acquire_current_dispatch(
        &self,
        module: &AtomIndex,
    ) -> Option<Arc<ActivatedExecutionModule>> {
        self.owner.load().dispatch.get(module).map(Arc::clone)
    }

    /// Observe one module's portable metadata without execution authority.
    pub(crate) fn observe_current<R>(
        &self,
        module: &AtomIndex,
        observe: impl FnOnce(Option<&DreamModule>) -> R,
    ) -> R {
        let current = self.owner.load();
        observe(
            current
                .dispatch
                .get(module)
                .map(|activated| activated.module()),
        )
    }

    /// Detach the metadata needed by crashdump and break-info reporting.
    pub(crate) fn metadata_observations(&self) -> Vec<DispatchModuleObservation> {
        let _accounting = self.owner.accounting.enter();
        self.owner
            .load()
            .dispatch
            .values()
            .map(|activated| DispatchModuleObservation {
                name: activated.module().module_name().clone(),
                instruction_count: activated.module().instructions.len(),
            })
            .collect()
    }

    /// `true` if the named module is currently dispatchable.
    pub(crate) fn contains(&self, module: &AtomIndex) -> bool {
        self.owner.load().dispatch.contains_key(module)
    }

    fn validate_vm(
        &self,
        activated: &ActivatedExecutionModule,
    ) -> Result<(), ForeignDispatchModule> {
        activated
            .belongs_to_vm(&self.owner.vm)
            .then_some(())
            .ok_or_else(|| ForeignDispatchModule {
                module: activated.module().module_name().clone(),
            })
    }

    /// Publish an activated generation only after exact-VM validation.
    pub(crate) fn register(
        &self,
        activated: Arc<ActivatedExecutionModule>,
        publish_etf_entries: bool,
    ) -> Result<(), ForeignDispatchModule> {
        self.register_batch(vec![activated], publish_etf_entries)
    }

    /// Publish one complete activated batch with one composite snapshot swap.
    pub(crate) fn register_batch(
        &self,
        activated: Vec<Arc<ActivatedExecutionModule>>,
        publish_etf_entries: bool,
    ) -> Result<(), ForeignDispatchModule> {
        let prepared = match self.prepare_registration_batch(&activated, publish_etf_entries) {
            Ok(prepared) => prepared,
            Err(ModuleRegistrationBatchPreparationError::Foreign(error)) => return Err(error),
            Err(ModuleRegistrationBatchPreparationError::Storage) => {
                panic!("module registry successor storage allocation failed")
            }
        };
        let (_, retirement) = prepared.commit();
        retirement
            .retire()
            .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
        Ok(())
    }

    /// Prepare one complete successor without exposing any dispatch member.
    ///
    /// The returned value retains the sole writer guard. Every collection that
    /// the publication changes has enough capacity before this method returns,
    /// so the later commit is an allocation-free snapshot swap.
    pub(crate) fn prepare_registration_batch(
        &self,
        activated: &[Arc<ActivatedExecutionModule>],
        publish_etf_entries: bool,
    ) -> Result<PreparedModuleRegistrationBatch<'_>, ModuleRegistrationBatchPreparationError> {
        self.owner.accounting.with_scope(|| {
            for module in activated {
                self.validate_vm(module)
                    .map_err(ModuleRegistrationBatchPreparationError::Foreign)?;
            }

            #[cfg(test)]
            if REJECT_NEXT_MODULE_REGISTRATION_PREPARATION.with(|reject| reject.take()) {
                return Err(ModuleRegistrationBatchPreparationError::Storage);
            }

            let writer = self
                .owner
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.owner.load();

            let added_exports = activated
                .iter()
                .try_fold(0usize, |total, activated| {
                    total.checked_add(activated.module().metadata.exports.len())
                })
                .ok_or(ModuleRegistrationBatchPreparationError::Storage)?;
            let added_functions = activated
                .iter()
                .try_fold(0usize, |total, activated| {
                    total.checked_add(activated.module().functions.len())
                })
                .ok_or(ModuleRegistrationBatchPreparationError::Storage)?;
            let added_imports = activated
                .iter()
                .try_fold(0usize, |total, activated| {
                    total.checked_add(activated.module().imports.len())
                })
                .ok_or(ModuleRegistrationBatchPreparationError::Storage)?;
            let etf_addition_count = if publish_etf_entries {
                added_exports
                    .checked_add(added_imports)
                    .ok_or(ModuleRegistrationBatchPreparationError::Storage)?
            } else {
                0
            };

            let mut replaced_modules = Vec::new();
            replaced_modules
                .try_reserve_exact(activated.len())
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let mut dispatch_additions = Vec::new();
            dispatch_additions
                .try_reserve_exact(activated.len())
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let mut export_additions = Vec::new();
            export_additions
                .try_reserve_exact(added_exports)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let mut function_additions = Vec::new();
            function_additions
                .try_reserve_exact(added_functions)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let mut etf_additions = Vec::new();
            etf_additions
                .try_reserve_exact(etf_addition_count)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;

            for activated in activated {
                let module = activated.module();
                let module_name = module.module_name().clone();
                replaced_modules.push(module_name.clone());
                for (function, arity) in &module.metadata.exports {
                    let entry = (
                        module_name.clone(),
                        module
                            .atom(*function)
                            .expect("an export belongs to its module atom image")
                            .clone(),
                        *arity,
                    );
                    export_additions.push(entry.clone());
                    if publish_etf_entries {
                        etf_additions.push(entry);
                    }
                }
                for function in &module.functions {
                    function_additions.push((
                        module_name.clone(),
                        module
                            .atom(function.name)
                            .expect("a function belongs to its module atom image")
                            .clone(),
                        function.arity,
                    ));
                }
                if publish_etf_entries {
                    for (import_module, function, arity) in &module.imports {
                        etf_additions.push((
                            module
                                .atom(*import_module)
                                .expect("an import module belongs to its module atom image")
                                .clone(),
                            module
                                .atom(*function)
                                .expect("an import function belongs to its module atom image")
                                .clone(),
                            *arity,
                        ));
                    }
                }
                let dispatch_name = activated
                    .atom(module.name)
                    .expect("an activated module retains its destination module name")
                    .clone();
                dispatch_additions.push((dispatch_name, Arc::clone(activated)));
            }

            let dispatch = current
                .dispatch
                .try_insert_modules(&dispatch_additions)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let exports = current
                .exports
                .try_update(&replaced_modules, &export_additions, &[], None)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let all_functions = current
                .all_functions
                .try_update(&replaced_modules, &function_additions, &[], None)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            let etf_active = if publish_etf_entries {
                current
                    .etf_active
                    .try_update(&[], &etf_additions, &[&current.etf_staged], None)
                    .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?
            } else {
                current.etf_active.clone()
            };
            let etf_staged = if publish_etf_entries {
                ModuleEntrySet::default()
            } else {
                current.etf_staged.clone()
            };

            // Retain exact module metadata before borrowing the trace registry.
            // Only this successful-current publication cohort receives deferred
            // patterns; staged or failed on-load owners never reach this seam.
            let mut trace_modules = Vec::new();
            trace_modules
                .try_reserve_exact(activated.len())
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            for activated in activated {
                let module = activated.module();
                let mut functions = Vec::new();
                functions
                    .try_reserve_exact(module.functions.len())
                    .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
                for function in &module.functions {
                    functions.push((
                        module
                            .atom(function.name)
                            .expect("a function belongs to its module atom image")
                            .clone(),
                        function.arity,
                    ));
                }
                let mut exported = Vec::new();
                exported
                    .try_reserve_exact(module.metadata.exports.len())
                    .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
                for (function, arity) in &module.metadata.exports {
                    exported.push((
                        module
                            .atom(*function)
                            .expect("an export belongs to its module atom image")
                            .clone(),
                        *arity,
                    ));
                }
                trace_modules.push((module.module_name().clone(), functions, exported));
            }
            let trace = dreamvm_bif_erlang::trace::prepare_selected_module_trace_publication(
                &self.owner.registries,
                &trace_modules,
            )
            .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;

            let generation = current
                .generation
                .checked_add(1)
                .expect("module publication generation exhausted");
            Ok(PreparedModuleRegistrationBatch {
                owner: &self.owner,
                _writer: writer,
                trace,
                next: Arc::new(ModulePublicationSnapshot {
                    generation,
                    dispatch: Arc::new(dispatch),
                    exports,
                    all_functions,
                    etf_active,
                    etf_staged,
                }),
            })
        })
    }

    /// Commit one successful delete with a single composite snapshot swap.
    ///
    /// The delete removes current dispatch, export, and function views while
    /// promoting every staged ETF export entry into the monotonic active view.
    /// An absent module returns before either half changes, so a failed delete
    /// does not become an empty code-index flip.
    pub(crate) fn remove(&self, module: &AtomIndex) -> bool {
        self.owner.accounting.with_scope(|| {
            let _writer = self
                .owner
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = self.owner.load();
            if !current.dispatch.contains_key(module) {
                return false;
            }
            let mut next = (*current).clone();
            next.etf_active = current
                .etf_active
                .try_update(&[], &[], &[&current.etf_staged], None)
                .unwrap_or_else(|_| panic!("ETF delete-promotion storage allocation failed"));
            next.etf_staged = ModuleEntrySet::default();
            next.dispatch = Arc::new(current.dispatch.without_module(module));
            next.exports = current.exports.without_module(module.atom());
            next.all_functions = current.all_functions.without_module(module.atom());
            self.owner.publish_code(next);
            true
        })
    }
}
