//! Per-VM dispatch for `persistent_term:*` BIFs (Chain S Phase 1).
//!
//! [`dispatch`] is the intercept entry point. [`BIF_REGISTRY`]/[`BifTable`] are retained
//! for MFA-presence lookup; their shim bodies panic if called (wiring bug).

use std::collections::HashMap;
use std::sync::Arc;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::bifs::{
    persistent_term_erase_0_inner, persistent_term_erase_1_inner, persistent_term_get_0_inner,
    persistent_term_get_1_inner, persistent_term_get_2_inner, persistent_term_info_0_inner,
    persistent_term_put_inner, persistent_term_put_new_2_inner,
};
use crate::store::PersistentTermTable;

/// Dispatch a `persistent_term:*` call through the per-VM table.
///
/// Returns `Some(result)` for known MFAs; `None` for unrecognised ones.
/// Called by `try_intercept_persistent_term` in `dreamvm-interp`.
pub fn dispatch(
    module: &str,
    function: &str,
    arity: u32,
    args: &[Term],
    table: &Arc<PersistentTermTable>,
) -> Option<Result<dreamvm_error::BifReturn, Exception>> {
    if module != "persistent_term" {
        return None;
    }
    let result = match (function, arity) {
        ("put", 2) => persistent_term_put_inner(args[0].clone(), args[1].clone(), table),
        ("put_new", 2) => {
            persistent_term_put_new_2_inner(args[0].clone(), args[1].clone(), table)
        }
        ("get", 0) => persistent_term_get_0_inner(table),
        ("get", 1) => persistent_term_get_1_inner(args[0].clone(), table),
        ("get", 2) => persistent_term_get_2_inner(args[0].clone(), args[1].clone(), table),
        ("erase", 0) => persistent_term_erase_0_inner(table),
        ("erase", 1) => persistent_term_erase_1_inner(args[0].clone(), table),
        ("info", 0) => persistent_term_info_0_inner(table),
        _ => return None,
    };
    Some(result.map(dreamvm_error::BifReturn::Term))
}

/// The BIF function pointer type (mirrors `dreamvm-bif-erlang`).
pub use dreamvm_error::BifFn;

/// Stub shim: panics if called. Real dispatch happens via [`dispatch`].
fn stub_shim(_args: &[Term]) -> Result<dreamvm_error::BifReturn, Exception> {
    panic!("persistent_term BIF shim called -- wiring bug: interpreter must intercept first")
}

/// A single BIF registration entry (stub for MFA-lookup; shim body panics).
pub struct BifEntry {
    /// The Erlang module (`"persistent_term"`).
    pub module: &'static str,
    /// The Erlang function name.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost hint (used by `xtask bif-gap-sweep`).
    pub cost: u32,
    /// Stub BIF body -- panics if called (wiring bug).
    pub func: BifFn,
}

/// Static `persistent_term:` BIF registry (7 entries).
///
/// The `func` fields are stubs that panic. The registry exists for:
/// - `cargo xtask bif-gap-sweep` MFA enumeration.
/// - `BifTable::extend` in test helpers that check MFA presence.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "persistent_term",
        function: "erase",
        arity: 0,
        cost: 2,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "erase",
        arity: 1,
        cost: 2,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 0,
        cost: 2,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 1,
        cost: 1,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "get",
        arity: 2,
        cost: 1,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "info",
        arity: 0,
        cost: 1,
        func: stub_shim,
    },
    BifEntry {
        module: "persistent_term",
        function: "put",
        arity: 2,
        cost: 2,
        func: stub_shim,
    },
    // --- put_new/2 (OTP 28.4+) -- atomic put-if-absent ---
    BifEntry {
        module: "persistent_term",
        function: "put_new",
        arity: 2,
        cost: 2,
        func: stub_shim,
    },
];

/// Runtime `persistent_term:` BIF dispatch table (MFA-lookup only).
///
/// Used for `bif_table.lookup` presence checks. NOT used for actual dispatch.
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

    /// Panics -- use the [`dispatch`] function instead.
    ///
    /// # Panics
    ///
    /// Always panics for persistent_term BIFs; this is a wiring bug.
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::BifReturn, Exception> {
        let entry = BIF_REGISTRY
            .get(bif.index() as usize)
            .expect("BifRef out of range");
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
