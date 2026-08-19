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
//! (`dreamvm-bif-traits`) so it can be installed on a
//! `dreamvm-process::ProcessTable` as `Arc<dyn ExportLookup>` without forcing
//! `dreamvm-process` to depend on this crate (both are at the same layer; a
//! direct dep would create a same-layer cycle). Each `Scheduler` constructs
//! one and shares it with its owned `ProcessTable`, so two `Scheduler`
//! instances in the same process no longer share export state (the prior
//! process-wide `static` made `function_exported/3` on Scheduler B return
//! `true` for modules only Scheduler A had loaded; surfaced only in multi-Vm
//! test runs because production has one Scheduler per process).
//!
//! Module removal: [`ExportRegistry::unregister_module`] drops a module's
//! entries from both sets when `code:delete/1` removes its current code
//! generation, so `erlang:function_exported/3` returns `false` post-delete,
//! matching OTP, where a deleted module's current code is gone (verified
//! against OTP 29.0.5: `function_exported/3` flips `false` on `code:delete`,
//! before `code:purge`). Both sets key on the module atom, so removal is
//! naturally module-scoped (see `unregister_module`). A subsequent reload
//! re-asserts the exports via the registration path.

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
/// `is_exported` reads. Independent VMs own distinct registries, while sibling
/// schedulers in one VM share this exact registry. The lock permits concurrent
/// lookups and serializes code publication and removal across those threads.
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
    /// Monotonic export-entry lifecycle used only by ETF `EXPORT_EXT`.
    /// Callable exports above are removed on `code:delete/1`; these entries
    /// remain forever once a successful code-index flip makes them active.
    etf_entries: RwLock<EtfExportEntries>,
}

#[derive(Default)]
struct EtfExportEntries {
    active: HashSet<(Atom, Atom, u32)>,
    staged: HashSet<(Atom, Atom, u32)>,
}

impl ExportRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Promote the current ETF staging table and the supplied declared
    /// module entries at one successful code-index commit.
    pub fn commit_etf_entries(&self, entries: &[(Atom, Atom, u32)]) {
        <Self as ExportLookup>::commit_etf_export_entries(self, entries);
    }

    /// Whether the active code index contains this ETF export entry.
    pub fn is_etf_entry_active(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        <Self as ExportLookup>::is_etf_export_entry_active(self, module, function, arity)
    }

    /// Add decoded external MFAs to the inactive staging table.
    pub fn stage_etf_entries(&self, entries: &[(Atom, Atom, u32)]) {
        <Self as ExportLookup>::stage_etf_export_entries(self, entries);
    }

    /// Register a set of exports for a loaded module.
    ///
    /// Called by `dreamvm-sched::Scheduler` when a module is loaded into the
    /// module table. The `exports` slice contains `(function_name, arity)`
    /// pairs for all exported functions in the module.
    ///
    /// # Panics
    ///
    /// Panics if the `entries` `RwLock` is poisoned, i.e. a prior holder of
    /// the write lock panicked while holding it.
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

    /// Register exports and local functions from decoded BEAM metadata.
    ///
    /// DREAM uses this for ERTS preloaded modules. Those modules are current
    /// before the code server starts, so `erlang:function_exported/3` must see
    /// their export tables immediately even though DREAM defers lowering an
    /// Erlang wrapper body until its first call. This method updates only the
    /// export and tracing views; it does not make the module dispatchable.
    pub fn register_module_metadata(&self, module: &dreamvm_loader::ModuleRepr) {
        let module_name = module.name.as_str();
        let exports: Vec<(&str, u32)> = module
            .exports
            .iter()
            .map(|export| (export.name.as_str(), export.arity))
            .collect();
        self.register_module_exports(module_name, &exports);

        let mut etf_entries = Vec::with_capacity(module.exports.len() + module.imports.len());
        etf_entries.extend(
            module
                .exports
                .iter()
                .map(|export| (module.name.clone(), export.name.clone(), export.arity)),
        );
        etf_entries.extend(
            module
                .imports
                .iter()
                .map(|import| (import.module.clone(), import.name.clone(), import.arity)),
        );
        self.commit_etf_entries(&etf_entries);

        let functions: Vec<(&str, u32)> = module
            .functions
            .iter()
            .map(|function| (function.name.as_str(), function.arity))
            .collect();
        self.register_module_functions_str(module_name, &functions);
    }

    /// Register the COMPLETE function set (exported + local) for a loaded
    /// module, the `&str` analogue of the trait method below. Called from the
    /// scheduler's preload path, which works in `&str`s.
    ///
    /// # Panics
    ///
    /// Panics if the `all_functions` `RwLock` is poisoned, i.e. a prior
    /// holder of the write lock panicked while holding it.
    pub fn register_module_functions_str(&self, module: &str, functions: &[(&str, u32)]) {
        let Ok(module_atom) = Atom::from_utf8(module.as_bytes()) else {
            return;
        };
        crate::trace::forget_module_breakpoints(module);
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

    /// Remove all of `module`'s functions from both the exported set
    /// (`entries`) and the complete function set (`all_functions`).
    ///
    /// The mirror of [`register_module_exports`](Self::register_module_exports) +
    /// [`register_module_functions_str`](Self::register_module_functions_str),
    /// called when `code:delete/1` removes a module's current code generation so
    /// `erlang:function_exported/3` and `trace_pattern/3`'s match count stop
    /// counting it. Both sets key on the module atom (the tuple's first element),
    /// so dropping module A's `(A, F, Ar)` entries cannot affect a same-named
    /// `(B, F, Ar)` still exported by module B -- no ref-counting needed.
    ///
    /// # Panics
    ///
    /// Panics if the `entries` or `all_functions` `RwLock` is poisoned, i.e.
    /// a prior holder of the write lock panicked while holding it.
    pub fn unregister_module(&self, module: &str) {
        let Ok(module_atom) = Atom::from_utf8(module.as_bytes()) else {
            return;
        };
        self.entries
            .write()
            .expect("export_registry RwLock poisoned")
            .retain(|(m, _, _)| *m != module_atom);
        self.all_functions
            .write()
            .expect("export_registry RwLock poisoned")
            .retain(|(m, _, _)| *m != module_atom);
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

    fn is_etf_export_entry_active(&self, module: &Atom, function: &Atom, arity: u32) -> bool {
        self.etf_entries
            .read()
            .expect("export_registry ETF RwLock poisoned")
            .active
            .contains(&(module.clone(), function.clone(), arity))
    }

    fn stage_etf_export_entries(&self, entries: &[(Atom, Atom, u32)]) {
        let mut state = self
            .etf_entries
            .write()
            .expect("export_registry ETF RwLock poisoned");
        for entry in entries {
            if !state.active.contains(entry) {
                state.staged.insert(entry.clone());
            }
        }
    }

    fn commit_etf_export_entries(&self, entries: &[(Atom, Atom, u32)]) {
        let mut state = self
            .etf_entries
            .write()
            .expect("export_registry ETF RwLock poisoned");
        let staged = std::mem::take(&mut state.staged);
        state.active.extend(staged);
        state.active.extend(entries.iter().cloned());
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
        crate::trace::forget_module_breakpoints(module.as_str());
        let mut guard = self
            .all_functions
            .write()
            .expect("export_registry RwLock poisoned");
        for (function, arity) in functions {
            guard.insert((module.clone(), function.clone(), *arity));
        }
    }

    fn unregister_module(&self, module: &Atom) {
        // Both sets key on the module atom, so retain-by-module is exact (the
        // inherent `&str` method re-interns; pass the already-interned atom
        // straight through instead).
        self.entries
            .write()
            .expect("export_registry RwLock poisoned")
            .retain(|(m, _, _)| m != module);
        self.all_functions
            .write()
            .expect("export_registry RwLock poisoned")
            .retain(|(m, _, _)| m != module);
    }

    fn count_matching_functions(
        &self,
        module: Option<&Atom>,
        function: Option<&Atom>,
        arity: Option<u32>,
        include_locals: bool,
    ) -> usize {
        // `global` scope counts only the exported subset; `local` /
        // `call_count` scope counts the full function set. OTP enumerates the
        // module's code-info function table and applies the breakpoint to each
        // match, returning the count (erl_bif_trace.c::erts_bif_trace_pattern_
        // helper -> erts_set_trace_pattern). DREAM mirrors that count here.
        //
        // Both tables are flat `(Module, Function, Arity)` sets across every
        // loaded module, so the `{'_','_','_'}` wildcard -- `module = None`,
        // which is what every OTP profiler installs -- is the same scan with
        // the module predicate dropped, not a per-module enumeration.
        let table = if include_locals {
            &self.all_functions
        } else {
            &self.entries
        };
        let guard = table.read().expect("export_registry RwLock poisoned");
        if module.is_none() && function.is_none() && arity.is_none() {
            return guard.len();
        }
        guard
            .iter()
            .filter(|(m, f, a)| {
                module.is_none_or(|want| m == want)
                    && function.is_none_or(|want| f == want)
                    && arity.is_none_or(|want| *a == want)
            })
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atom(s: &str) -> Atom {
        Atom::from_utf8(s.as_bytes()).expect("test atom")
    }

    /// `unregister_module` drops only the named module's entries, leaving a
    /// same-named `{Function, Arity}` exported by a sibling module intact. The
    /// registry keys on the module atom, so removal is module-scoped, not
    /// `{F, A}`-scoped -- the property that lets `code:delete(a)` flip
    /// `function_exported(a, helper, 1)` to `false` without touching
    /// `function_exported(b, helper, 1)`.
    #[test]
    fn unregister_module_is_module_scoped_not_fa_scoped() {
        let reg = ExportRegistry::new();
        // Two modules export the SAME helper/1; module `a` also has a local.
        reg.register_module_exports("a", &[("helper", 1)]);
        reg.register_module_functions_str("a", &[("helper", 1), ("priv", 0)]);
        reg.register_module_exports("b", &[("helper", 1)]);
        reg.register_module_functions_str("b", &[("helper", 1)]);

        assert!(reg.is_exported(&atom("a"), &atom("helper"), 1));
        assert!(reg.is_exported(&atom("b"), &atom("helper"), 1));

        reg.unregister_module("a");

        // `a`'s export AND its local are gone; `b`'s same-named export survives.
        assert!(!reg.is_exported(&atom("a"), &atom("helper"), 1));
        assert!(reg.is_exported(&atom("b"), &atom("helper"), 1));
        assert_eq!(
            reg.count_matching_functions(Some(&atom("a")), None, None, true),
            0,
            "module a's full function set must be cleared"
        );
        assert_eq!(
            reg.count_matching_functions(Some(&atom("b")), None, None, true),
            1,
            "module b's function set must be untouched"
        );
    }

    /// A reload after `unregister_module` re-asserts the exports: removal is not
    /// sticky, so `code:delete` followed by an auto-reload restores
    /// `function_exported/3 = true`.
    #[test]
    fn reload_after_unregister_re_registers_exports() {
        let reg = ExportRegistry::new();
        reg.register_module_exports("a", &[("helper", 1)]);
        reg.unregister_module("a");
        assert!(!reg.is_exported(&atom("a"), &atom("helper"), 1));
        reg.register_module_exports("a", &[("helper", 1)]);
        assert!(reg.is_exported(&atom("a"), &atom("helper"), 1));
    }

    #[test]
    fn decoded_metadata_registers_only_the_modules_real_exports() {
        let module = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("factorial fixture must parse");
        let registry = ExportRegistry::new();

        registry.register_module_metadata(&module);

        assert!(registry.is_exported(&atom("factorial"), &atom("fact"), 1));
        assert!(!registry.is_exported(&atom("factorial"), &atom("fact"), 2));
        assert!(!registry.is_exported(&atom("factorial"), &atom("missing"), 0));
        assert!(!registry.is_exported(&atom("missing_module"), &atom("fact"), 1));
    }

    #[test]
    fn etf_entries_are_staged_then_monotonically_committed() {
        let registry = ExportRegistry::new();
        let entry = (atom("missing_mod"), atom("missing_fun"), 2);

        registry.stage_etf_export_entries(std::slice::from_ref(&entry));
        assert!(!registry.is_etf_entry_active(&entry.0, &entry.1, entry.2));
        assert!(!registry.is_exported(&entry.0, &entry.1, entry.2));

        registry.commit_etf_entries(&[]);
        assert!(registry.is_etf_entry_active(&entry.0, &entry.1, entry.2));
        assert!(!registry.is_exported(&entry.0, &entry.1, entry.2));

        registry.unregister_module("missing_mod");
        assert!(registry.is_etf_entry_active(&entry.0, &entry.1, entry.2));
    }

    #[test]
    fn etf_entry_lifecycle_is_isolated_per_vm_registry() {
        let first_vm = ExportRegistry::new();
        let second_vm = ExportRegistry::new();
        let entry = (atom("vm_local_mod"), atom("callback"), 0);

        first_vm.stage_etf_export_entries(std::slice::from_ref(&entry));
        first_vm.commit_etf_entries(&[]);

        assert!(first_vm.is_etf_entry_active(&entry.0, &entry.1, entry.2));
        assert!(!second_vm.is_etf_entry_active(&entry.0, &entry.1, entry.2));
    }

    #[test]
    fn on_load_failure_waits_for_an_unrelated_flip_but_imports_are_active() {
        let registry = ExportRegistry::new();
        let import = (atom("dependency"), atom("declared_only"), 1);
        let callback_stub = (atom("callback"), atom("created_during_on_load"), 0);

        // The validated staging flip happens before the callback begins.
        registry.commit_etf_entries(std::slice::from_ref(&import));
        registry.stage_etf_export_entries(std::slice::from_ref(&callback_stub));
        assert!(registry.is_etf_entry_active(&import.0, &import.1, import.2));
        assert!(
            !registry.is_etf_entry_active(&callback_stub.0, &callback_stub.1, callback_stub.2,)
        );

        // A failed callback performs no flip. The next unrelated successful
        // code-index commit promotes the surviving staged stub.
        registry.commit_etf_entries(&[(atom("other"), atom("loaded"), 0)]);
        assert!(registry.is_etf_entry_active(&callback_stub.0, &callback_stub.1, callback_stub.2,));

        let successful = ExportRegistry::new();
        successful.commit_etf_entries(std::slice::from_ref(&import));
        successful.stage_etf_export_entries(std::slice::from_ref(&callback_stub));
        // A successful callback owns its second (possibly empty) flip.
        successful.commit_etf_entries(&[]);
        assert!(successful.is_etf_entry_active(
            &callback_stub.0,
            &callback_stub.1,
            callback_stub.2,
        ));
    }

    #[test]
    fn delete_promotes_staged_etf_entries_but_purge_does_not_flip() {
        let delete_stub = (atom("delete_stub"), atom("f"), 0);
        let delete_registry = ExportRegistry::new();
        delete_registry.stage_etf_export_entries(std::slice::from_ref(&delete_stub));
        // Successful delete is an empty code-index flip.
        delete_registry.commit_etf_entries(&[]);
        delete_registry.unregister_module("delete_stub");
        assert!(
            delete_registry.is_etf_entry_active(&delete_stub.0, &delete_stub.1, delete_stub.2,)
        );

        let purge_stub = (atom("purge_stub"), atom("f"), 0);
        let purge_registry = ExportRegistry::new();
        purge_registry.stage_etf_export_entries(std::slice::from_ref(&purge_stub));
        // Purging old code does not touch either ETF table.
        assert!(!purge_registry.is_etf_entry_active(&purge_stub.0, &purge_stub.1, purge_stub.2,));
    }
}
