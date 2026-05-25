//! Graph data types and query methods.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rizer_symbols::{FunctionRef, ModuleRef};

/// Per-module call-graph fragment.
///
/// Carries the module's defined functions and the edges out of each.
/// Iteration order on every field is deterministic (BTreeMap / BTreeSet).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleCallGraph {
    /// The module this fragment describes.
    pub module: ModuleRef,
    /// Functions defined in this module. A function with no callees
    /// still appears here.
    pub defined: BTreeSet<FunctionRef>,
    /// Calls to functions in the same module.
    pub local_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    /// Static remote calls (literal module + name in the originating
    /// `Cerl::Call`).
    pub remote_calls: BTreeMap<FunctionRef, BTreeSet<FunctionRef>>,
    /// Count of unresolved call sites per caller. Includes
    /// non-fname `Cerl::Apply`, non-literal-target `Cerl::Call`, and
    /// arity-overflow cases.
    pub dynamic_call_count: BTreeMap<FunctionRef, u32>,
}

impl ModuleCallGraph {
    /// All callees (local + remote, no dynamic) of `caller`.
    /// Returns an empty iterator when `caller` is not in
    /// [`Self::defined`].
    pub fn direct_callees(&self, caller: &FunctionRef) -> impl Iterator<Item = &FunctionRef> + '_ {
        let local = self.local_calls.get(caller).into_iter().flatten();
        let remote = self.remote_calls.get(caller).into_iter().flatten();
        local.chain(remote)
    }

    /// Number of unresolved call sites originating from `caller`.
    /// Returns 0 when `caller` has no recorded dynamic calls.
    pub fn dynamic_count(&self, caller: &FunctionRef) -> u32 {
        self.dynamic_call_count.get(caller).copied().unwrap_or(0)
    }
}

/// Whole-program call graph stitched from per-module fragments.
///
/// Static remote calls whose target function (specific
/// Module:Function/Arity, not just Module) is defined in the program
/// resolve into queryable edges; calls whose target function is not
/// defined in any of the program's modules are reported via
/// [`Self::unresolved_remote_calls`] and do not surface in
/// [`Self::direct_callees`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramCallGraph {
    /// Per-module fragments, keyed by module name. Iteration is
    /// deterministic.
    pub modules: BTreeMap<ModuleRef, ModuleCallGraph>,
}

impl ProgramCallGraph {
    /// All callees of `caller` (local + remote within the program).
    pub fn direct_callees<'a>(
        &'a self,
        caller: &'a FunctionRef,
    ) -> impl Iterator<Item = &'a FunctionRef> + 'a {
        self.modules
            .get(caller.module())
            .into_iter()
            .flat_map(move |frag| frag.direct_callees(caller))
            .filter(|callee| self.contains_function(callee))
    }

    /// All known callers of `callee` across the program. O(E) over
    /// total edges. Each caller is yielded at most once even when it
    /// appears in both `local_calls` and `remote_calls` for the same
    /// callee (matches xref's relation-set semantics;
    /// `xref_base.erl:1685-1688` `sofs:union` naturally deduplicates).
    pub fn direct_callers<'a>(
        &'a self,
        callee: &'a FunctionRef,
    ) -> impl Iterator<Item = &'a FunctionRef> + 'a {
        // Collect with dedup: a caller present in both local_calls and
        // remote_calls for the same callee would otherwise be yielded
        // twice from the chained iterators.
        let mut seen: BTreeSet<&'a FunctionRef> = BTreeSet::new();
        let mut out: Vec<&'a FunctionRef> = Vec::new();
        for frag in self.modules.values() {
            for (caller, targets) in frag.local_calls.iter().chain(frag.remote_calls.iter()) {
                if targets.contains(callee) && seen.insert(caller) {
                    out.push(caller);
                }
            }
        }
        out.into_iter()
    }

    /// Transitive callees: BFS over [`Self::direct_callees`]. Each
    /// `FunctionRef` appears at most once. The traversal root is not
    /// included unless reachable from itself via a cycle.
    pub fn reachable_from(&self, root: &FunctionRef) -> Vec<FunctionRef> {
        bfs(root, |f| self.direct_callees(f).cloned().collect())
    }

    /// Transitive callers: reverse BFS.
    pub fn reverse_reachable_from(&self, root: &FunctionRef) -> Vec<FunctionRef> {
        bfs(root, |f| self.direct_callers(f).cloned().collect())
    }

    /// Strongly-connected components in reverse topological order
    /// (leaves first). Singleton SCCs are included; a non-recursive
    /// function is its own one-element component.
    pub fn sccs(&self) -> Vec<Vec<FunctionRef>> {
        crate::scc::tarjan(self)
    }

    /// Static-remote calls whose target function (specific
    /// Module:Function/Arity, not just Module) is not defined in any
    /// of the program's modules. A call to `mod_a:nonexistent/0` is
    /// included even when `mod_a` is present but does not define
    /// `nonexistent/0`. This matches xref's function-level filter
    /// (`xref_base.erl:1706` `family_difference(XU, F)`).
    ///
    /// Yields `(caller, target)` pairs in `(caller, target)`
    /// lexicographic order; this falls out of `BTreeMap` iteration
    /// (modules-by-`ModuleRef`, callers-by-`FunctionRef`,
    /// targets-by-`FunctionRef`) -- a future swap to `HashMap` would
    /// silently break it.
    pub fn unresolved_remote_calls(
        &self,
    ) -> impl Iterator<Item = (&FunctionRef, &FunctionRef)> + '_ {
        self.modules.values().flat_map(move |frag| {
            frag.remote_calls.iter().flat_map(move |(caller, targets)| {
                targets
                    .iter()
                    .filter(move |t| !self.contains_function(t))
                    .map(move |t| (caller, t))
            })
        })
    }

    /// Every defined function across the program, in
    /// `(module, name, arity)` order.
    pub fn all_defined(&self) -> impl Iterator<Item = &FunctionRef> + '_ {
        self.modules.values().flat_map(|frag| frag.defined.iter())
    }

    fn contains_function(&self, f: &FunctionRef) -> bool {
        self.modules
            .get(f.module())
            .is_some_and(|frag| frag.defined.contains(f))
    }
}

/// Breadth-first traversal. The root is not included in the output
/// unless a cycle reaches it. Visit order is BFS layer-by-layer with
/// within-layer order determined by the `successors` closure.
fn bfs<F>(root: &FunctionRef, mut successors: F) -> Vec<FunctionRef>
where
    F: FnMut(&FunctionRef) -> Vec<FunctionRef>,
{
    let mut visited: BTreeSet<FunctionRef> = BTreeSet::new();
    let mut queue: VecDeque<FunctionRef> = VecDeque::new();
    let mut out: Vec<FunctionRef> = Vec::new();
    for next in successors(root) {
        if visited.insert(next.clone()) {
            queue.push_back(next);
        }
    }
    while let Some(f) = queue.pop_front() {
        out.push(f.clone());
        for next in successors(&f) {
            if visited.insert(next.clone()) {
                queue.push_back(next);
            }
        }
    }
    out
}
