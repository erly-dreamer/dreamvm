//! Global loaded-module export registry for `erlang:function_exported/3`.
//!
//! `erlang:function_exported(Module, Function, Arity)` must return `true`
//! for any function that is currently exported by a loaded module. The
//! `dreamvm-bif-erlang` crate cannot directly access the scheduler's module
//! table (it is a lower layer), so the scheduler populates this global
//! registry whenever a module is loaded. `function_exported/3` then checks
//! here as the fallback after the BIF-table check.
//!
//! Pre-1.0: no module purge or hot-reload path removes entries (hot reload
//! adds a new version but export sets are stable; `purge` is a v0.6+
//! concern). The registry is append-only during a single run.

use std::collections::HashSet;
use std::sync::RwLock;

/// The global export registry: `(module_name, function_name, arity)`.
static REGISTRY: RwLock<Option<HashSet<(String, String, u32)>>> = RwLock::new(None);

fn registry() -> std::sync::RwLockReadGuard<'static, Option<HashSet<(String, String, u32)>>> {
    REGISTRY.read().expect("export_registry RwLock poisoned")
}

fn registry_write() -> std::sync::RwLockWriteGuard<'static, Option<HashSet<(String, String, u32)>>>
{
    REGISTRY.write().expect("export_registry RwLock poisoned")
}

/// Register a set of exports for a loaded module.
///
/// Called by `dreamvm-sched::Scheduler` when a module is loaded into the
/// module table. The `exports` slice contains `(function_name, arity)` pairs
/// for all exported functions in the module.
pub fn register_module_exports(module: &str, exports: &[(&str, u32)]) {
    let mut guard = registry_write();
    let set = guard.get_or_insert_with(HashSet::new);
    for (function, arity) in exports {
        set.insert((module.to_string(), function.to_string(), *arity));
    }
}

/// Check whether `(module, function, arity)` is exported by any currently
/// loaded module.
pub fn is_exported(module: &str, function: &str, arity: u32) -> bool {
    let guard = registry();
    match &*guard {
        Some(set) => set.contains(&(module.to_string(), function.to_string(), arity)),
        None => false,
    }
}
