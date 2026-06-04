//! BIF registry and runtime dispatch table for `dreamvm-persistent-term`.
//!
//! [`BIF_REGISTRY`] is a static array of all v0.3 `persistent_term:` BIFs.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! This module mirrors the shape of `dreamvm-bif-erlang::dispatch` and
//! `dreamvm-bif-maps::dispatch` exactly: same [`BifEntry`] struct, same
//! [`BifFn`] type alias, same [`BifTable`] API.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::bifs::{
    persistent_term_erase_0_inner, persistent_term_erase_1_inner, persistent_term_get_0_inner,
    persistent_term_get_1_inner, persistent_term_get_2_inner, persistent_term_info_0_inner,
    persistent_term_put_inner,
};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type (mirrors `dreamvm-bif-erlang`).
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_put(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 2);
    persistent_term_put_inner(args[0].clone(), args[1].clone()).map(dreamvm_error::BifReturn::Term)
}

fn shim_get_0(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 0);
    persistent_term_get_0_inner().map(dreamvm_error::BifReturn::Term)
}

fn shim_get_1(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 1);
    persistent_term_get_1_inner(args[0].clone()).map(dreamvm_error::BifReturn::Term)
}

fn shim_get_2(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 2);
    persistent_term_get_2_inner(args[0].clone(), args[1].clone())
        .map(dreamvm_error::BifReturn::Term)
}

fn shim_erase_0(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 0);
    persistent_term_erase_0_inner().map(dreamvm_error::BifReturn::Term)
}

fn shim_erase_1(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 1);
    persistent_term_erase_1_inner(args[0].clone()).map(dreamvm_error::BifReturn::Term)
}

fn shim_info(args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    debug_assert_eq!(args.len(), 0);
    persistent_term_info_0_inner().map(dreamvm_error::BifReturn::Term)
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"persistent_term"`).
    pub module: &'static str,
    /// The function name, e.g. `"get"`.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost charged to the calling process.
    pub cost: u32,
    /// The BIF body function pointer (via per-arity shim).
    pub func: BifFn,
}

// ---------------------------------------------------------------------------
// BIF_REGISTRY
// ---------------------------------------------------------------------------

/// The v0.3 static `persistent_term:` BIF registry.
///
/// 7 BIFs: `put/2`, `get/0`, `get/1`, `get/2`, `erase/0`, `erase/1`,
/// `info/0`. Entries are in module-function-arity alphabetical order.
///
/// Cost rationale:
/// - `get/1`, `get/2`: `cost = 1` -- O(1) HashMap lookup + Term deep copy.
///   The deep copy cost is bounded by term size, which is small at v0.3.
/// - `get/0`: `cost = 2` -- O(n) iteration over all entries + list build.
/// - `put/2`: `cost = 2` -- O(1) HashMap insert with write-lock acquire.
/// - `erase/0`: `cost = 2` -- O(n) HashMap clear.
/// - `erase/1`: `cost = 2` -- O(1) HashMap remove with write-lock acquire.
/// - `info/0`: `cost = 1` -- O(1) len + size computation.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- erase/0 (DREAM extension: erase all) ---
    BifEntry {
        module: "persistent_term",
        function: "erase",
        arity: 0,
        cost: 2,
        func: shim_erase_0,
    },
    // --- erase/1 ---
    BifEntry {
        module: "persistent_term",
        function: "erase",
        arity: 1,
        cost: 2,
        func: shim_erase_1,
    },
    // --- get/0 (return all [{K,V}]) ---
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 0,
        cost: 2,
        func: shim_get_0,
    },
    // --- get/1 (raises badarg if missing) ---
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 1,
        cost: 1,
        func: shim_get_1,
    },
    // --- get/2 (returns default if missing) ---
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 2,
        cost: 1,
        func: shim_get_2,
    },
    // --- info/0 ---
    BifEntry {
        module: "persistent_term",
        function: "info",
        arity: 0,
        cost: 1,
        func: shim_info,
    },
    // --- put/2 ---
    BifEntry {
        module: "persistent_term",
        function: "put",
        arity: 2,
        cost: 2,
        func: shim_put,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime `persistent_term:` BIF dispatch table.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. API mirrors
/// `dreamvm-bif-erlang::BifTable` exactly.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(BIF_REGISTRY.len());
        for (idx, entry) in BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let bif_ref = BifRef::new(idx as u32);
            let existing = by_mfa.insert(key, bif_ref);
            debug_assert!(
                existing.is_none(),
                "duplicate BIF registration for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a BIF by MFA.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<BifRef> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Retrieve the `BifEntry` for a resolved [`BifRef`].
    pub fn entry(&self, bif: BifRef) -> Option<&'static BifEntry> {
        BIF_REGISTRY.get(bif.index() as usize)
    }

    /// Dispatch a BIF call by [`BifRef`].
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::BifReturn, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (persistent_term registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        (entry.func)(args)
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
