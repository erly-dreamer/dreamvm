//! [`ModuleRegistry`]: in-memory module store mapping atom names to
//! their loaded [`ModuleRepr`].

use std::collections::BTreeMap;

use erly_symbols::Atom;

use crate::ModuleRepr;

/// In-memory module registry: maps module-name atoms to their loaded
/// [`ModuleRepr`].
///
/// Single-threaded at v0.1 (`&mut self` on writes). Concurrent access
/// is deferred to v0.2 per the scope doc's open questions; the scheduler
/// in `dreamvm-sched` will drive the concurrency model decision.
///
/// Iteration order is deterministic (sorted by atom string) because the
/// underlying store is a [`BTreeMap`]. HashMap would be O(1) lookup but
/// non-deterministic iteration; determinism makes tests and diagnostic
/// output stable without extra effort.
#[derive(Debug, Default)]
pub struct ModuleRegistry {
    modules: BTreeMap<Atom, ModuleRepr>,
}

impl ModuleRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            modules: BTreeMap::new(),
        }
    }

    /// Register a module.
    ///
    /// Returns the previous [`ModuleRepr`] for that module name if one
    /// existed, `None` on a fresh insert. The hot-reload protocol
    /// (curr/old versioning) is deferred to v0.2+; this crate performs
    /// a silent replace and hands the displaced entry back to the caller
    /// in case they need it.
    pub fn register(&mut self, module: ModuleRepr) -> Option<ModuleRepr> {
        self.modules.insert(module.name.clone(), module)
    }

    /// Look up a module by name.
    ///
    /// O(log n) in the number of registered modules (BTreeMap lookup on
    /// [`Atom`], which implements `Ord`).
    pub fn lookup(&self, name: &Atom) -> Option<&ModuleRepr> {
        self.modules.get(name)
    }

    /// Returns the number of registered modules.
    pub fn len(&self) -> usize {
        self.modules.len()
    }

    /// Returns `true` if no modules are registered.
    pub fn is_empty(&self) -> bool {
        self.modules.is_empty()
    }

    /// Iterator over `(&Atom, &ModuleRepr)` pairs in deterministic
    /// (lexicographic by module name) order.
    pub fn iter(&self) -> impl Iterator<Item = (&Atom, &ModuleRepr)> + '_ {
        self.modules.iter()
    }
}
