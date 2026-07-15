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
//! Module removal: [`ExportRegistry::unregister_module`] drops a module's
//! entries from both sets when `code:delete/1` removes its current code
//! generation, so `erlang:function_exported/3` returns `false` post-delete --
//! matching OTP, where a deleted module's current code is gone (verified against
//! OTP 29.0.1: `function_exported/3` flips `false` on `code:delete`, before
//! `code:purge`). Both sets key on the module atom, so removal is naturally
//! module-scoped (see `unregister_module`). A subsequent reload re-asserts the
//! exports via the registration path.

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
            reg.count_matching_functions(&atom("a"), None, None, true),
            0,
            "module a's full function set must be cleared"
        );
        assert_eq!(
            reg.count_matching_functions(&atom("b"), None, None, true),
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
}
