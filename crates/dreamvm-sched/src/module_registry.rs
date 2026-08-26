//! One atomic per-VM callable-module publication owner.
//!
//! Dispatch owners, callable exports, trace enumeration, and active/staged ETF
//! export entries are fields of one immutable snapshot. Every reader loads that
//! same snapshot through either [`ModuleRegistry`] or its narrow
//! [`dreamvm_bif_traits::ExportLookup`] projection. A code publication prepares
//! every replacement field first, then exposes the complete generation with one
//! `ArcSwap` store.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use dreamvm_bif_traits::ExportLookup;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::DreamModule;
use dreamvm_loader::ModuleRepr;
use dreamvm_term::{AtomIndex, VmIdentityDomain};
use erly_symbols::Atom;

type ExportEntry = (Atom, Atom, u32);
pub(crate) type DispatchTable = HashMap<AtomIndex, Arc<ActivatedExecutionModule>>;

/// Detached metadata for one dispatchable generation.
pub(crate) struct DispatchModuleObservation {
    pub(crate) name: Atom,
    pub(crate) instruction_count: usize,
}

/// One coherently acquired dispatch table and its publication generation.
pub(crate) struct CurrentDispatchSnapshot {
    pub(crate) generation: u64,
    pub(crate) dispatch: Arc<DispatchTable>,
}

/// A dispatch publication named an activated owner from another VM.
#[derive(Debug, thiserror::Error)]
#[error("activated module {module} belongs to another VM")]
pub(crate) struct ForeignDispatchModule {
    pub(crate) module: Atom,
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
    vm: VmIdentityDomain,
    current: ArcSwap<ModulePublicationSnapshot>,
    writer: Mutex<()>,
    code_load_epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
}

impl ModulePublicationOwner {
    fn load(&self) -> Arc<ModulePublicationSnapshot> {
        self.current.load_full()
    }

    fn mutate_non_code(&self, mutate: impl FnOnce(&mut ModulePublicationSnapshot)) {
        let _writer = self
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = self.load();
        let mut next = (*current).clone();
        mutate(&mut next);
        self.current.store(Arc::new(next));
    }

    fn publish_code(&self, mut next: ModulePublicationSnapshot) {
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
        self.owner.mutate_non_code(|next| {
            for entry in entries {
                if !next.etf_active.contains(entry) {
                    next.etf_staged.insert(entry.clone());
                }
            }
        });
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
        dreamvm_bif_erlang::trace::forget_module_breakpoints(module.as_str());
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
        code_load_epoch: Arc<dreamvm_interp::CodeLoadEpoch>,
    ) -> Self {
        Self {
            owner: Arc::new(ModulePublicationOwner {
                vm,
                current: ArcSwap::from_pointee(ModulePublicationSnapshot::default()),
                writer: Mutex::new(()),
                code_load_epoch,
            }),
        }
    }

    /// Create the resident-independent observation view of this exact owner.
    pub(crate) fn export_lookup(&self) -> Arc<dyn ExportLookup> {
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
            generation: current.generation,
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

    /// Add one preloaded module's non-dispatch metadata in one snapshot.
    pub(crate) fn register_preloaded_metadata(&self, module: &ModuleRepr) {
        let _writer = self
            .owner
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = self.owner.load();
        let mut next = (*current).clone();
        let module_name = module.name.clone();
        next.exports.retain(|(owner, _, _)| owner != &module_name);
        next.exports.extend(
            module
                .exports
                .iter()
                .map(|export| (module_name.clone(), export.name.clone(), export.arity)),
        );
        next.all_functions
            .retain(|(owner, _, _)| owner != &module_name);
        next.all_functions.extend(
            module
                .functions
                .iter()
                .map(|function| (module_name.clone(), function.name.clone(), function.arity)),
        );
        next.etf_active.extend(next.etf_staged.drain());
        next.etf_active.extend(
            module
                .exports
                .iter()
                .map(|export| (module_name.clone(), export.name.clone(), export.arity)),
        );
        next.etf_active.extend(
            module
                .imports
                .iter()
                .map(|import| (import.module.clone(), import.name.clone(), import.arity)),
        );
        dreamvm_bif_erlang::trace::forget_module_breakpoints(module.name.as_str());
        self.owner.publish_code(next);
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
        for module in &activated {
            self.validate_vm(module)?;
        }

        let _writer = self
            .owner
            .writer
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let current = self.owner.load();
        let mut next = (*current).clone();
        let mut dispatch = (*current.dispatch).clone();

        if publish_etf_entries {
            next.etf_active.extend(next.etf_staged.drain());
        }
        let mut reloaded_modules = Vec::with_capacity(activated.len());
        for activated in activated {
            let module = activated.module();
            let module_name = module.module_name().clone();
            reloaded_modules.push(module_name.clone());
            next.exports.retain(|(owner, _, _)| owner != &module_name);
            next.exports
                .extend(module.metadata.exports.iter().map(|(function, arity)| {
                    (
                        module_name.clone(),
                        module
                            .atom(*function)
                            .expect("an export belongs to its module atom image")
                            .clone(),
                        *arity,
                    )
                }));
            next.all_functions
                .retain(|(owner, _, _)| owner != &module_name);
            next.all_functions
                .extend(module.functions.iter().map(|function| {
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
                next.etf_active
                    .extend(module.metadata.exports.iter().map(|(function, arity)| {
                        (
                            module_name.clone(),
                            module
                                .atom(*function)
                                .expect("an export belongs to its module atom image")
                                .clone(),
                            *arity,
                        )
                    }));
                next.etf_active.extend(module.imports.iter().map(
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
            dispatch.insert(dispatch_name, activated);
        }
        next.dispatch = Arc::new(dispatch);
        for module in reloaded_modules {
            dreamvm_bif_erlang::trace::forget_module_breakpoints(module.as_str());
        }
        self.owner.publish_code(next);
        Ok(())
    }

    /// Remove current dispatch, export, and function views with one swap.
    pub(crate) fn remove(&self, module: &AtomIndex) -> bool {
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
        let mut dispatch = (*current.dispatch).clone();
        dispatch.remove(module);
        next.dispatch = Arc::new(dispatch);
        next.exports.retain(|(owner, _, _)| owner != module.atom());
        next.all_functions
            .retain(|(owner, _, _)| owner != module.atom());
        self.owner.publish_code(next);
        true
    }
}
