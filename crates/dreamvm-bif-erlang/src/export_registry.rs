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
///
/// Beyond `function_exported/3`, this also serves `trace_pattern/3`'s
/// match-count enumeration: `entries` (exported) answers the `global` scope
/// and `all_functions` (exported + local) answers the `local` / `call_count`
/// scope.
#[derive(Default)]
pub struct ExportRegistry {
    entries: RwLock<HashSet<(Atom, Atom, u32)>>,
    /// The COMPLETE function set (exported + local) per loaded module, the
    /// enumeration source for `trace_pattern/3`'s match count. `entries` is the
    /// exported subset used by `function_exported/3` and the default `global`
    /// trace scope; this set adds the locals the `[local]` / `[call_count]`
    /// scope counts. Populated alongside `entries` at module-load time.
    all_functions: RwLock<HashSet<(Atom, Atom, u32)>>,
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

    /// Register the COMPLETE function set (exported + local) for a loaded
    /// module, the `&str` analogue of the trait method below. Called from the
    /// scheduler's preload path, which works in `&str`s.
    pub fn register_module_functions_str(&self, module: &str, functions: &[(&str, u32)]) {
        let Ok(module_atom) = Atom::from_utf8(module.as_bytes()) else {
            return;
        };
        let mut guard = self
            .all_functions
            .write()
            .expect("export_registry RwLock poisoned");
        for (function, arity) in functions {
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

    fn register_module_functions(&self, module: &Atom, functions: &[(Atom, u32)]) {
        let mut guard = self
            .all_functions
            .write()
            .expect("export_registry RwLock poisoned");
        for (function, arity) in functions {
            guard.insert((module.clone(), function.clone(), *arity));
        }
    }

    fn count_matching_functions(
        &self,
        module: &Atom,
        function: Option<&Atom>,
        arity: Option<u32>,
        include_locals: bool,
    ) -> usize {
        // `global` scope counts only the exported subset; `local` /
        // `call_count` scope counts the full function set. OTP enumerates the
        // module's code-info function table and applies the breakpoint to each
        // match, returning the count (erl_bif_trace.c::erts_bif_trace_pattern_
        // helper -> erts_set_trace_pattern). DREAM mirrors that count here.
        let table = if include_locals {
            &self.all_functions
        } else {
            &self.entries
        };
        let guard = table.read().expect("export_registry RwLock poisoned");
        guard
            .iter()
            .filter(|(m, f, a)| {
                m == module
                    && function.is_none_or(|want| f == want)
                    && arity.is_none_or(|want| *a == want)
            })
            .count()
    }
}
