//! One atomic per-VM callable-module publication owner.
//!
//! Dispatch owners, callable exports, trace enumeration, and active/staged ETF
//! export entries are fields of one immutable snapshot. Every reader loads that
//! same snapshot through either [`ModuleRegistry`] or its narrow
//! [`dreamvm_bif_traits::ExportLookup`] projection. A code publication prepares
//! every replacement field first, then exposes the complete generation with one
//! `ArcSwap` store.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use arc_swap::ArcSwap;
use dreamvm_bif_traits::ExportLookup;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::DreamModule;
use dreamvm_term::{AtomIndex, VmIdentityDomain};
use erly_symbols::Atom;

type ExportEntry = (Atom, Atom, u32);
pub(crate) type DispatchTable = HashMap<AtomIndex, Arc<ActivatedExecutionModule>>;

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
    exports: HashSet<ExportEntry>,
    all_functions: HashSet<ExportEntry>,
    etf_active: HashSet<ExportEntry>,
    etf_staged: HashSet<ExportEntry>,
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
            for entry in entries {
                if !next.etf_active.contains(entry) {
                    next.etf_staged.insert(entry.clone());
                }
            }
            self.owner.current.store(Arc::new(next));
        })
    }

    fn commit_etf_export_entries(&self, entries: &[ExportEntry]) {
        self.owner.mutate_non_code(|next| {
            next.etf_active.extend(next.etf_staged.drain());
            next.etf_active.extend(entries.iter().cloned());
        });
    }

    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]) {
        self.owner.mutate_non_code(|next| {
            next.exports.retain(|(owner, _, _)| owner != module);
            next.exports.extend(
                exports
                    .iter()
                    .map(|(function, arity)| (module.clone(), function.clone(), *arity)),
            );
        });
    }

    fn register_module_functions(&self, module: &Atom, functions: &[(Atom, u32)]) {
        dreamvm_bif_erlang::trace::forget_module_breakpoints_on(
            &self.owner.registries,
            module.as_str(),
        );
        self.owner.mutate_non_code(|next| {
            next.all_functions.retain(|(owner, _, _)| owner != module);
            next.all_functions.extend(
                functions
                    .iter()
                    .map(|(function, arity)| (module.clone(), function.clone(), *arity)),
            );
        });
    }

    fn unregister_module(&self, module: &Atom) {
        self.owner.mutate_non_code(|next| {
            next.exports.retain(|(owner, _, _)| owner != module);
            next.all_functions.retain(|(owner, _, _)| owner != module);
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

            let added_exports = activated.iter().try_fold(0usize, |total, activated| {
                total.checked_add(activated.module().metadata.exports.len())
            });
            let added_functions = activated.iter().try_fold(0usize, |total, activated| {
                total.checked_add(activated.module().functions.len())
            });
            let added_imports = activated.iter().try_fold(0usize, |total, activated| {
                total.checked_add(activated.module().imports.len())
            });
            let Some(dispatch_capacity) = current.dispatch.len().checked_add(activated.len())
            else {
                return Err(ModuleRegistrationBatchPreparationError::Storage);
            };
            let Some(export_capacity) = current.exports.len().checked_add(
                added_exports.ok_or(ModuleRegistrationBatchPreparationError::Storage)?,
            ) else {
                return Err(ModuleRegistrationBatchPreparationError::Storage);
            };
            let Some(function_capacity) = current.all_functions.len().checked_add(
                added_functions.ok_or(ModuleRegistrationBatchPreparationError::Storage)?,
            ) else {
                return Err(ModuleRegistrationBatchPreparationError::Storage);
            };
            let Some(etf_capacity) = current
                .etf_active
                .len()
                .checked_add(current.etf_staged.len())
                .and_then(|total| total.checked_add(added_exports?))
                .and_then(|total| total.checked_add(added_imports?))
            else {
                return Err(ModuleRegistrationBatchPreparationError::Storage);
            };

            let mut dispatch = HashMap::new();
            dispatch
                .try_reserve(dispatch_capacity)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            dispatch.extend(
                current
                    .dispatch
                    .iter()
                    .map(|(name, owner)| (name.clone(), Arc::clone(owner))),
            );

            let mut exports = HashSet::new();
            exports
                .try_reserve(export_capacity)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            exports.extend(current.exports.iter().cloned());

            let mut all_functions = HashSet::new();
            all_functions
                .try_reserve(function_capacity)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            all_functions.extend(current.all_functions.iter().cloned());

            let mut etf_active = HashSet::new();
            etf_active
                .try_reserve(etf_capacity)
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            etf_active.extend(current.etf_active.iter().cloned());
            if publish_etf_entries {
                etf_active.extend(current.etf_staged.iter().cloned());
            }

            let mut etf_staged = HashSet::new();
            etf_staged
                .try_reserve(current.etf_staged.len())
                .map_err(|_| ModuleRegistrationBatchPreparationError::Storage)?;
            if !publish_etf_entries {
                etf_staged.extend(current.etf_staged.iter().cloned());
            }

            for activated in activated {
                let module = activated.module();
                let module_name = module.module_name().clone();
                exports.retain(|(owner, _, _)| owner != &module_name);
                exports.extend(module.metadata.exports.iter().map(|(function, arity)| {
                    (
                        module_name.clone(),
                        module
                            .atom(*function)
                            .expect("an export belongs to its module atom image")
                            .clone(),
                        *arity,
                    )
                }));
                all_functions.retain(|(owner, _, _)| owner != &module_name);
                all_functions.extend(module.functions.iter().map(|function| {
                    (
                        module_name.clone(),
                        module
                            .atom(function.name)
                            .expect("a function belongs to its module atom image")
                            .clone(),
                        function.arity,
                    )
                }));
                if publish_etf_entries {
                    etf_active.extend(module.metadata.exports.iter().map(|(function, arity)| {
                        (
                            module_name.clone(),
                            module
                                .atom(*function)
                                .expect("an export belongs to its module atom image")
                                .clone(),
                            *arity,
                        )
                    }));
                    etf_active.extend(module.imports.iter().map(
                        |(import_module, function, arity)| {
                            (
                                module
                                    .atom(*import_module)
                                    .expect("an import module belongs to its module atom image")
                                    .clone(),
                                module
                                    .atom(*function)
                                    .expect("an import function belongs to its module atom image")
                                    .clone(),
                                *arity,
                            )
                        },
                    ));
                }
                let dispatch_name = activated
                    .atom(module.name)
                    .expect("an activated module retains its destination module name")
                    .clone();
                dispatch.insert(dispatch_name, Arc::clone(activated));
            }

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
            next.etf_active.extend(next.etf_staged.drain());
            let mut dispatch = (*current.dispatch).clone();
            dispatch.remove(module);
            next.dispatch = Arc::new(dispatch);
            next.exports.retain(|(owner, _, _)| owner != module.atom());
            next.all_functions
                .retain(|(owner, _, _)| owner != module.atom());
            self.owner.publish_code(next);
            true
        })
    }
}
