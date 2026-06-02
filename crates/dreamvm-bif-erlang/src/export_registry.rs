//! Global loaded-module export registry for `erlang:function_exported/3`.
//!
//! `erlang:function_exported(Module, Function, Arity)` must return `true`
//! for any function that is currently exported by a loaded module. The
//! `dreamvm-bif-erlang` crate cannot directly access the scheduler's module
//! table (it is a lower layer), so the scheduler populates this global
//! registry whenever a module is loaded. `function_exported/3` then checks
//! here as the fallback after the BIF-table check.
//!
//! Keys are `erly_symbols::Atom` (already-interned, Arc-shared) rather than
//! `String` so neither register nor lookup allocates per call. The Atom hash
//! is a cheap pointer-derived value.
//!
//! Pre-1.0 acknowledged design gaps (deferred):
//!
//! - **No module purge / hot-reload path removes entries.** Hot reload adds
//!   the new version's exports; the old set survives forever. `code:purge`
//!   is a v0.6+ concern (the export set is stable for nearly every module).
//!
//! - **Process-wide global, not per-Scheduler.** Two `Scheduler` instances
//!   in the same process share state -- a module loaded by Scheduler A is
//!   visible to Scheduler B's `function_exported/3` checks. Production
//!   has one Scheduler per process; tests can have many. Per-Scheduler
//!   isolation would need the export lookup threaded through
//!   `ProcessBifCtx` (a substantial BIF-surface change that didn't fit
//!   this chunk; documented in the backlog).

use std::collections::HashSet;
use std::sync::RwLock;

use erly_symbols::Atom;

/// The global export registry: `(module, function, arity)` keys.
///
/// `Atom` is `Arc`-shared and pointer-hashed, so lookup neither allocates
/// nor walks a `String` byte-by-byte.
static REGISTRY: RwLock<Option<HashSet<(Atom, Atom, u32)>>> = RwLock::new(None);

fn registry() -> std::sync::RwLockReadGuard<'static, Option<HashSet<(Atom, Atom, u32)>>> {
    REGISTRY.read().expect("export_registry RwLock poisoned")
}

fn registry_write() -> std::sync::RwLockWriteGuard<'static, Option<HashSet<(Atom, Atom, u32)>>> {
    REGISTRY.write().expect("export_registry RwLock poisoned")
}

/// Register a set of exports for a loaded module.
///
/// Called by `dreamvm-sched::Scheduler` when a module is loaded into the
/// module table. The `exports` slice contains `(function_name, arity)`
/// pairs for all exported functions in the module.
pub fn register_module_exports(module: &str, exports: &[(&str, u32)]) {
    let Ok(module_atom) = Atom::from_utf8(module.as_bytes()) else {
        return;
    };
    let mut guard = registry_write();
    let set = guard.get_or_insert_with(HashSet::new);
    for (function, arity) in exports {
        let Ok(function_atom) = Atom::from_utf8(function.as_bytes()) else {
            continue;
        };
        set.insert((module_atom.clone(), function_atom.clone(), *arity));
    }
}

/// Check whether `(module, function, arity)` is exported by any currently
/// loaded module. The `Atom` keys are pointer-hashed; no allocation.
pub fn is_exported(module: &Atom, function: &Atom, arity: u32) -> bool {
    let guard = registry();
    match &*guard {
        Some(set) => set.contains(&(module.clone(), function.clone(), arity)),
        None => false,
    }
}
