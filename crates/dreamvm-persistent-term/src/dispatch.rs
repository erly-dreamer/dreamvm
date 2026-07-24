//! Per-VM dispatch for `persistent_term` BIFs.
//!
//! ## Two dispatch paths
//!
//! **VM context present (normal runtime).** `dreamvm-interp` intercepts a
//! `persistent_term:` call before the BIF table is consulted and routes it
//! through [`dispatch`], which delegates to the per-VM [`PersistentTermTable`].
//! All reads and writes land in the correct store for the calling VM.
//!
//! **VM context absent (unit tests, direct-dispatch fixtures).** No table is
//! reachable, so the call falls through to [`BifTable::dispatch`], which runs
//! the fallback body registered in [`BIF_REGISTRY`]. Each fallback returns the
//! value an empty store would return, so the no-context path behaves like an
//! empty `persistent_term` rather than a crash:
//!
//! | BIF         | no-context return            |
//! |-------------|------------------------------|
//! | `get/0`     | `[]`                         |
//! | `get/1`     | `badarg`                     |
//! | `get/2`     | the supplied default         |
//! | `erase/1`   | `false`                      |
//! | `info/0`    | `#{count => 0, memory => 0}` |
//! | `put/2`     | `badarg`                     |
//! | `put_new/2` | `badarg`                     |
//!
//! Writes raise `badarg` here because the table is genuinely unreachable
//! without a VM context; a typed error is preferable to a crashing VM.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use dreamvm_error::{BifCostMetadata, BifSchedule, ReductionChargeOwner};
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::bifs::{
    persistent_term_erase_1_inner, persistent_term_get_0_inner, persistent_term_get_1_inner,
    persistent_term_get_2_inner, persistent_term_info_0_inner, persistent_term_put_inner,
    persistent_term_put_new_2_inner,
};
use crate::helpers::{atom_term, badarg};
use crate::store::PersistentTermTable;

/// Result of a per-VM persistent-term operation.
///
/// `reductions` is work observed by the operation itself, not a copied hint
/// from the fallback registry. The interpreter applies its scheduling-policy
/// multiplier to this value. OTP charges one reduction per entry visited by
/// `get/0` and `info/0`; constant-time operations report zero additional work,
/// leaving any baseline cost to the dispatch machinery that invoked them.
pub struct DispatchResult {
    /// Native result or exception from the operation.
    pub outcome: dreamvm_error::NativeOutcome,
    /// Additional raw reductions performed by the operation.
    pub reductions: u32,
}

// ---------------------------------------------------------------------------
// Empty-table fallback shims (Path 2: proc_ctx absent)
// ---------------------------------------------------------------------------
//
// These are invoked when the interpreter has no ProcessBifCtx (unit tests,
// direct-Dispatcher fixtures). They return honest empty-table values so the
// no-ctx path behaves as if persistent_term is empty rather than crashing.
//
// OTP sources cited in the module-level doc.

fn fallback_get_0(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // Empty table -> empty list.
    dreamvm_error::NativeOutcome::Return(Term::nil())
}

fn fallback_get_1(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // Key absent in empty table -> badarg.
    dreamvm_error::NativeOutcome::Except(badarg())
}

fn fallback_get_2(args: &[Term]) -> dreamvm_error::NativeOutcome {
    // Key absent -> return Default (args[1]).
    dreamvm_error::NativeOutcome::Return(args[1].clone())
}

fn fallback_erase_1(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // Key absent in empty table -> false.
    static FALSE_ATOM: OnceLock<Atom> = OnceLock::new();
    dreamvm_error::NativeOutcome::Return(Term::atom(
        FALSE_ATOM
            .get_or_init(|| Atom::from_utf8(b"false").expect("atom"))
            .clone(),
    ))
}

fn fallback_info_0(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // Empty table -> #{count => 0, memory => 0}.
    // Matches OTP's `do_info` MAP2(count_term, memory_term) with both zeroed.
    static COUNT_KEY: OnceLock<Atom> = OnceLock::new();
    static MEMORY_KEY: OnceLock<Atom> = OnceLock::new();
    let count_key = atom_term("count", &COUNT_KEY);
    let memory_key = atom_term("memory", &MEMORY_KEY);
    // SAFETY: "count" < "memory" in lexicographic atom order; pairs are in
    // strictly ascending BEAM term order by construction.
    let map = Term::map_from_sorted_unchecked(vec![
        (count_key, Term::from(0i64)),
        (memory_key, Term::from(0i64)),
    ]);
    dreamvm_error::NativeOutcome::Return(map)
}

fn fallback_put_2(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // No table reachable without proc_ctx -- honest failure.
    dreamvm_error::NativeOutcome::Except(badarg())
}

fn fallback_put_new_2(_args: &[Term]) -> dreamvm_error::NativeOutcome {
    // No table reachable without proc_ctx -- honest failure.
    dreamvm_error::NativeOutcome::Except(badarg())
}

/// Dispatch a `persistent_term:*` call through the per-VM table.
///
/// Returns the native outcome and operation-observed reduction cost for known
/// MFAs; returns `None` for unrecognised ones. Called by the interpreter's
/// external-call paths, which charge the returned cost through their active
/// scheduling policy.
///
/// # Panics
///
/// Panics if a known BIF is invoked with fewer arguments than its arity. The
/// interpreter always supplies the arguments matching the dispatched arity.
pub fn dispatch(
    module: &str,
    function: &str,
    arity: u32,
    args: &[Term],
    table: &Arc<PersistentTermTable>,
) -> Option<DispatchResult> {
    if module != "persistent_term" {
        return None;
    }
    let result = match (function, arity) {
        ("put", 2) => persistent_term_put_inner(args[0].clone(), args[1].clone(), table),
        ("put_new", 2) => persistent_term_put_new_2_inner(args[0].clone(), args[1].clone(), table),
        ("get", 0) => persistent_term_get_0_inner(table),
        ("get", 1) => persistent_term_get_1_inner(args[0].clone(), table),
        ("get", 2) => persistent_term_get_2_inner(args[0].clone(), args[1].clone(), table),
        ("erase", 1) => persistent_term_erase_1_inner(args[0].clone(), table),
        ("info", 0) => persistent_term_info_0_inner(table),
        _ => return None,
    };
    Some(match result {
        Ok((term, reductions)) => DispatchResult {
            outcome: dreamvm_error::NativeOutcome::Return(term),
            reductions,
        },
        Err(error) => DispatchResult {
            outcome: dreamvm_error::NativeOutcome::Except(error),
            reductions: 0,
        },
    })
}

/// Function pointer signature for a `persistent_term` BIF fallback body,
/// re-exported from `dreamvm-error`.
pub use dreamvm_error::BifFn;

/// A single BIF registration entry.
///
/// `func` is the fallback body used when no VM context is reachable (see the
/// module-level overview). Real per-VM dispatch happens via [`dispatch`] when a
/// [`PersistentTermTable`] is available.
pub struct BifEntry {
    /// The Erlang module (`"persistent_term"`).
    pub module: &'static str,
    /// The Erlang function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost hint for the fallback body. Per-VM dispatch reports its
    /// own observed cost via [`DispatchResult`] instead.
    pub cost: u32,
    /// Metadata recording that reduction charging is owned by the live runtime
    /// intercept, not the fallback body.
    pub cost_metadata: BifCostMetadata,
    /// Fallback BIF body used when no VM context is reachable.
    pub func: BifFn,
}

const RUNTIME_INTERCEPT_COST_METADATA: BifCostMetadata =
    BifCostMetadata::explicit(ReductionChargeOwner::RuntimeIntercept, BifSchedule::Normal);

/// Static `persistent_term` BIF registry: one entry per supported function.
///
/// Each `func` is a no-panic fallback that returns the value an empty store
/// would return. The registry drives MFA discovery, BIF-table construction, and
/// fallback dispatch via [`BifTable::dispatch`] when no VM context is reachable.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "persistent_term",
        function: "erase",
        arity: 1,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_erase_1,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 0,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_get_0,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 1,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_get_1,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 2,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_get_2,
    },
    BifEntry {
        module: "persistent_term",
        function: "info",
        arity: 0,
        cost: 1,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_info_0,
    },
    BifEntry {
        module: "persistent_term",
        function: "put",
        arity: 2,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_put_2,
    },
    BifEntry {
        module: "persistent_term",
        function: "put_new",
        arity: 2,
        cost: 2,
        cost_metadata: RUNTIME_INTERCEPT_COST_METADATA,
        func: fallback_put_new_2,
    },
];

/// MFA index over [`BIF_REGISTRY`], for `persistent_term:` presence checks.
///
/// Real per-VM dispatch goes through [`dispatch`]; this table resolves a
/// module/function/arity to a [`BifRef`] and runs the fallback body when no VM
/// context is reachable (see [`Self::dispatch`]).
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build from [`BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            by_mfa.insert(
                (
                    entry.module.to_string(),
                    entry.function.to_string(),
                    entry.arity,
                ),
                BifRef::new(idx as u32),
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA, returning a `BifRef` if known.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        self.by_mfa
            .get(&(module.to_string(), function.to_string(), arity))
            .copied()
    }

    /// Return the `BifEntry` for a `BifRef`.
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Run a BIF's fallback body, used when no VM context is reachable.
    ///
    /// Each fallback returns the value an empty store would return (see the
    /// module-level overview). Prefer the module-level [`dispatch`] function
    /// when a [`PersistentTermTable`] is available, since it reads and writes
    /// the real per-VM store.
    ///
    /// # Errors
    ///
    /// Returns `Err` when the fallback raises: `badarg` for `get/1`, `put/2`,
    /// and `put_new/2`.
    ///
    /// # Panics
    ///
    /// Panics if `bif` does not index a registered entry.
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY
            .get(bif.index() as usize)
            .expect("BifRef out of range");
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_fallback_registration_names_the_runtime_intercept_as_owner() {
        assert_eq!(BIF_REGISTRY.len(), 7);
        assert!(BIF_REGISTRY.iter().all(|entry| {
            entry.cost_metadata
                == BifCostMetadata::explicit(
                    ReductionChargeOwner::RuntimeIntercept,
                    BifSchedule::Normal,
                )
        }));
    }
}
