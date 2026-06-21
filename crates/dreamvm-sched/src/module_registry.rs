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
//! The two are always populated together (`register_module` registers
//! both; `preload_embedded_modules` registers both) and conceptually
//! form the "modules known to this Scheduler" subsystem. Bundling them
//! is the first step of the `Scheduler` god-object decomposition (see
//! `docs/design/sched-decomposition.md`).

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_bif_erlang::ExportRegistry;
use dreamvm_ir::DreamModule;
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
}
