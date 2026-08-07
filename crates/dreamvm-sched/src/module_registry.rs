//! Per-`Scheduler` module + export registry.
//!
//! Bundles the two state pieces that together answer "what modules can
//! this scheduler dispatch to, and what are their exported functions?":
//!
//! - `dispatch_table`: `AtomIndex -> Arc<DreamModule>` -- the
//!   authoritative cross-module dispatch table. `CallExt` / `CallExtOnly`
//!   resolve through it; the auto-loader inserts on `code:ensure_loaded/1`;
//!   the boot preload seeds it with the DREAM-shipped fixtures.
//!   Stored as `Arc<HashMap<...>>` so in-flight `ProcessBifCtx` snapshots
//!   keep the old view while a `register_module` swaps the registry to a
//!   new `Arc`.
//!
//! - `export_registry`: `Arc<ExportRegistry>` -- the per-Scheduler
//!   export set that `erlang:function_exported/3` answers against.
//!   Threaded into `ProcessTable::export_lookup` at construction so the
//!   BIF reads through `&mut ProcessTable` without having to reach the
//!   dispatch table directly.
//!
//! Ordinary loads populate both tables together (`register_module` registers
//! both; `preload_embedded_modules` registers both). ERTS preloaded modules are
//! the exception: their export metadata is visible at startup, while DREAM
//! lowers an Erlang wrapper body lazily when it is first dispatched. Together
//! these tables form the "modules known to this Scheduler" subsystem.

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_bif_erlang::ExportRegistry;
use dreamvm_ir::DreamModule;
use dreamvm_loader::ModuleRepr;
use dreamvm_term::AtomIndex;

/// The per-`Scheduler` module + export view.
///
/// Construction: start with the `Arc<HashMap>` returned by
/// `preload_embedded_modules` and an `Arc<ExportRegistry>`. Both are
/// populated by the preload helper; passing them into `ModuleRegistry::new`
/// is the seam.
pub struct ModuleRegistry {
    /// Cross-module dispatch table. `Arc<HashMap>` so in-flight
    /// `ProcessBifCtx` clones keep the snapshot they were built with.
    dispatch_table: Arc<HashMap<AtomIndex, Arc<DreamModule>>>,
    /// `erlang:function_exported/3` answer-set. Shared with the
    /// `ProcessTable::export_lookup` slot.
    export_registry: Arc<ExportRegistry>,
}

impl ModuleRegistry {
    fn append_declared_etf_entries(
        module: &DreamModule,
        entries: &mut Vec<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    ) {
        entries.reserve(module.metadata.exports.len() + module.imports.len());
        entries.extend(module.metadata.exports.iter().map(|(function, arity)| {
            (module.name.atom().clone(), function.atom().clone(), *arity)
        }));
        entries.extend(module.imports.iter().map(|(module, function, arity)| {
            (module.atom().clone(), function.atom().clone(), *arity)
        }));
    }

    /// Publish a successful code-index flip for one declared module image.
    pub fn commit_etf_entries_for(&self, module: &DreamModule) {
        self.commit_etf_entries_for_modules(std::iter::once(module));
    }

    /// Publish one atomic successful flip for a complete module batch.
    pub fn commit_etf_entries_for_modules<'a>(
        &self,
        modules: impl IntoIterator<Item = &'a DreamModule>,
    ) {
        let mut entries = Vec::new();
        for module in modules {
            Self::append_declared_etf_entries(module, &mut entries);
        }
        self.export_registry.commit_etf_entries(&entries);
    }

    /// Build a registry from a pre-populated dispatch table and export
    /// registry (the typical path is via `preload_embedded_modules`
    /// followed by `Scheduler::register_module` for caller modules).
    pub fn new(
        dispatch_table: Arc<HashMap<AtomIndex, Arc<DreamModule>>>,
        export_registry: Arc<ExportRegistry>,
    ) -> Self {
        Self {
            dispatch_table,
            export_registry,
        }
    }

    /// Snapshot of the current dispatch table.
    ///
    /// Callers that need to keep a reference past a borrow checkpoint
    /// should `Arc::clone` it; the in-flight `ProcessBifCtx` does
    /// exactly that.
    pub fn dispatch_table(&self) -> &Arc<HashMap<AtomIndex, Arc<DreamModule>>> {
        &self.dispatch_table
    }

    /// Shared clone of the export registry (for the
    /// `ProcessTable::export_lookup` install path).
    pub fn export_registry(&self) -> Arc<ExportRegistry> {
        Arc::clone(&self.export_registry)
    }

    /// Add a preloaded module's decoded export metadata without installing a
    /// dispatchable module.
    ///
    /// ERTS preloaded modules are already current when OTP starts its code
    /// server. DREAM mirrors that visibility here while retaining lazy lowering
    /// for wrapper bytecode that is not called during boot.
    pub fn register_preloaded_metadata(&self, module: &ModuleRepr) {
        self.export_registry.register_module_metadata(module);
    }

    /// `true` if the named module is currently dispatchable.
    pub fn contains(&self, module: &AtomIndex) -> bool {
        self.dispatch_table.contains_key(module)
    }

    /// Look up a module in the dispatch table.
    pub fn get(&self, module: &AtomIndex) -> Option<&Arc<DreamModule>> {
        self.dispatch_table.get(module)
    }

    /// Iterate `(name, module)` pairs in the dispatch table.
    pub fn iter(&self) -> impl Iterator<Item = (&AtomIndex, &Arc<DreamModule>)> {
        self.dispatch_table.iter()
    }

    /// Register a freshly-loaded module.
    ///
    /// Replaces the entire `Arc<HashMap>` with a new one containing the
    /// added entry so that in-flight `ProcessBifCtx` clones keep the
    /// old snapshot. The export-registry update is in-place (the
    /// `ExportRegistry` is interior-mutable).
    pub fn register(&mut self, module: Arc<DreamModule>) {
        // Populate exports so `erlang:function_exported/3` sees them, and the
        // full function set so `trace_pattern({M,'_','_'}, ...)` can enumerate
        // the match count (exported subset for `global`, all for `local` /
        // `call_count`).
        {
            let mod_name = module.name.atom().as_str();
            let exports: Vec<(&str, u32)> = module
                .metadata
                .exports
                .iter()
                .map(|(f, a): &(AtomIndex, u32)| (f.atom().as_str(), *a))
                .collect();
            self.export_registry
                .register_module_exports(mod_name, &exports);
            let functions: Vec<(&str, u32)> = module
                .functions
                .iter()
                .map(|f| (f.name.atom().as_str(), f.arity))
                .collect();
            self.export_registry
                .register_module_functions_str(mod_name, &functions);
        }
        let mut map: HashMap<AtomIndex, Arc<DreamModule>> = (*self.dispatch_table).clone();
        map.insert(module.name.clone(), module);
        self.dispatch_table = Arc::new(map);
    }

    /// Drop a module from the dispatch table (the mirror of [`Self::register`]).
    ///
    /// Called when `code:delete/1` removes a module's *current* code generation:
    /// the module is no longer dispatchable as current, so the next cross-module
    /// call must miss and re-trigger the auto-load hook (which, with the
    /// code-server `curr` now `None`, loads the fresh `.beam` from the code path
    /// into both code-server `curr` and this table). Without this, the stale
    /// pre-delete copy stays resident and dispatch never re-loads -- which broke
    /// Elixir protocol consolidation on a cold `mix run` (the consolidated beam
    /// never became dispatch-resident, so `Protocol.consolidated?/1` -- a
    /// dispatch call to `__protocol__(:consolidated?)` -- read the stale `false`).
    ///
    /// Like [`Self::register`], this swaps the whole `Arc<HashMap>` so in-flight
    /// `ProcessBifCtx` snapshots keep the view they were cloned with; a process
    /// executing a live frame in the removed module holds its own
    /// `Arc<DreamModule>` and runs to completion (OTP's "old code keeps running"
    /// contract). The export registry is updated in lockstep: removing the
    /// module's current code makes its exports invisible to
    /// `erlang:function_exported/3` (OTP 29.0.5 flips the answer `false` on
    /// `code:delete`, before `code:purge`); a subsequent reload re-asserts the
    /// same exports via [`Self::register`].
    ///
    /// No-op when the module is absent (idempotent), so a `register_module`-only
    /// boot fixture -- which has no code-server entry and is never the target of
    /// a successful `code:delete` -- is never affected.
    pub fn remove(&mut self, module: &AtomIndex) {
        if !self.dispatch_table.contains_key(module) {
            return;
        }
        self.export_registry
            .unregister_module(module.atom().as_str());
        let mut map: HashMap<AtomIndex, Arc<DreamModule>> = (*self.dispatch_table).clone();
        map.remove(module);
        self.dispatch_table = Arc::new(map);
    }
}
