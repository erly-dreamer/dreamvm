//! Per-Scheduler loaded-module export registry for `erlang:function_exported/3`.
//!
//! `erlang:function_exported(Module, Function, Arity)` must return `true`
//! for any function that is currently exported by a loaded module. The
//! `dreamvm-bif-erlang` crate cannot directly access the scheduler's module
//! table (it is a lower layer), so the scheduler populates this registry
//! whenever a module is loaded. `function_exported/3` then checks here as
//! the fallback after the BIF-table check.
//!
//! Keys are `erly_symbols::Atom` (already-interned, Arc-shared) rather than
//! `String` so neither register nor lookup allocates per call. The Atom hash
//! is a cheap pointer-derived value.
//!
//! `ExportRegistry` implements the [`ExportLookup`] trait
//! (`dreamvm-bif-traits`, layer 5) so it can be installed on a
//! `dreamvm-process::ProcessTable` as `Arc<dyn ExportLookup>` without forcing
//! `dreamvm-process` to depend on this crate (both are layer 6; a direct dep
//! would create a same-layer cycle). Each `Scheduler` constructs one and
//! shares it with its owned `ProcessTable`, so two `Scheduler` instances in
//! the same process no longer share export state (the prior process-wide
//! `static` made `function_exported/3` on Scheduler B return `true` for
//! modules only Scheduler A had loaded; surfaced only in multi-Vm test runs
//! because production has one Scheduler per process).
//!
//! Pre-1.0 acknowledged design gap (deferred):
//!
//! - **No module purge / hot-reload path removes entries.** Hot reload adds
//!   the new version's exports; the old set survives until the Scheduler is
//!   dropped. `code:purge` is a v0.6+ concern (the export set is stable for
//!   nearly every module).

use std::collections::HashSet;
use std::sync::RwLock;

use dreamvm_bif_traits::ExportLookup;
use erly_symbols::Atom;

/// One Scheduler's view of the loaded-module export table.
///
/// Constructed once per `Scheduler`; populated by `register_module_exports`
/// from `Scheduler::register_module` (and the scheduler-internal preload
/// path). Queried via the `ExportLookup` trait from `bif_function_exported`.
///
/// The interior `RwLock` is shared writer / reader: registration writes;
/// `is_exported` reads. v0.5 is single-scheduler so contention is none in
/// practice; the lock is in place so a future multi-scheduler runtime can
/// share one registry across cooperating schedulers without redesign.
#[derive(Default)]
pub struct ExportRegistry {
    entries: RwLock<HashSet<(Atom, Atom, u32)>>,
}

impl ExportRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a set of exports for a loaded module.
    ///
    /// Called by `dreamvm-sched::Scheduler` when a module is loaded into the
    /// module table. The `exports` slice contains `(function_name, arity)`
    /// pairs for all exported functions in the module.
    pub fn register_module_exports(&self, module: &str, exports: &[(&str, u32)]) {
        let Ok(module_atom) = Atom::from_utf8(module.as_bytes()) else {
            return;
        };
        let mut guard = self
            .entries
            .write()
            .expect("export_registry RwLock poisoned");
        for (function, arity) in exports {
            let Ok(function_atom) = Atom::from_utf8(function.as_bytes()) else {
                continue;
            };
            guard.insert((module_atom.clone(), function_atom.clone(), *arity));
        }
    }
}

impl ExportLookup for ExportRegistry {
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        let guard = self
            .entries
            .read()
            .expect("export_registry RwLock poisoned");
        guard.contains(&(module.clone(), function.clone(), arity))
    }

    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]) {
        let mut guard = self
            .entries
            .write()
            .expect("export_registry RwLock poisoned");
        for (function, arity) in exports {
            guard.insert((module.clone(), function.clone(), *arity));
        }
    }
}
