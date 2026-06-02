//! BIF registry and runtime dispatch table for `dreamvm-bif-maps`.
//!
//! [`BIF_REGISTRY`] is a static array of all v0.3 maps: BIFs.
//! [`HO_BIF_REGISTRY`] is the v0.4 higher-order BIF set: BIFs that take a
//! `Fun` argument and call it via `BifProcess::apply_fun`.
//!
//! Two separate registries: `BIF_REGISTRY` stores `BifFn` pure-BIF function
//! pointers; `HO_BIF_REGISTRY` stores metadata only (HO BIF bodies are
//! generic over `P: BifProcess` so they can name `P::Ctx<'_>`, and `fn`
//! pointers cannot be generic). `HoBifTable::dispatch::<P>` maps the registry
//! index to the matching generic function.
//!
//! The interpreter's `dispatch_loop` checks `HoBifTable` as a third fallback
//! after `BifTable` (erlang BIFs) and `ProcessBifTable` (process BIFs).

use std::collections::HashMap;

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::access::{
    maps_find_inner, maps_get_2_inner, maps_get_3_inner, maps_put_inner, maps_remove_inner,
    maps_take_inner, maps_update_inner, maps_with_inner, maps_without_inner,
};
use crate::combination::maps_merge_inner;
use crate::construction::{
    maps_from_keys_inner, maps_from_list_inner, maps_is_key_inner, maps_new_inner, maps_size_inner,
    maps_to_list_inner,
};
use crate::erts_internal::bif_map_next_inner;
use crate::higher_order::{
    maps_filter_ho, maps_filtermap_ho, maps_fold_ho, maps_foreach_ho, maps_map_ho,
    maps_update_with_3_ho, maps_update_with_4_ho,
};
use crate::iteration::{maps_keys_inner, maps_values_inner};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type (mirrors `dreamvm-bif-erlang`).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_new(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    maps_new_inner()
}

fn shim_from_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    maps_from_list_inner(args[0].clone())
}

fn shim_to_list(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    maps_to_list_inner(args[0].clone())
}

fn shim_from_keys(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_from_keys_inner(args[0].clone(), args[1].clone())
}

fn shim_size(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    maps_size_inner(args[0].clone())
}

fn shim_is_key(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_is_key_inner(args[0].clone(), args[1].clone())
}

fn shim_get_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_get_2_inner(args[0].clone(), args[1].clone())
}

fn shim_get_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    maps_get_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_find(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_find_inner(args[0].clone(), args[1].clone())
}

fn shim_put(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    maps_put_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_update(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    maps_update_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_remove(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_remove_inner(args[0].clone(), args[1].clone())
}

fn shim_take(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_take_inner(args[0].clone(), args[1].clone())
}

fn shim_without(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_without_inner(args[0].clone(), args[1].clone())
}

fn shim_with(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_with_inner(args[0].clone(), args[1].clone())
}

fn shim_keys(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    maps_keys_inner(args[0].clone())
}

fn shim_values(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    maps_values_inner(args[0].clone())
}

fn shim_merge(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    maps_merge_inner(args[0].clone(), args[1].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"maps"`).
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

/// The v0.3 static `maps:` BIF registry.
///
/// 18 BIFs in 5 categories: construction/sizing, access/update, iteration,
/// combination, and the `get/3` default-value variant. Entries are in
/// module-function-arity alphabetical order.
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- Construction + size (cost = 1-3) ---
    BifEntry {
        module: "maps",
        function: "new",
        arity: 0,
        cost: 1,
        func: shim_new,
    },
    BifEntry {
        module: "maps",
        function: "from_list",
        arity: 1,
        cost: 3,
        func: shim_from_list,
    },
    BifEntry {
        module: "maps",
        function: "from_keys",
        arity: 2,
        cost: 3,
        func: shim_from_keys,
    },
    BifEntry {
        module: "maps",
        function: "to_list",
        arity: 1,
        cost: 2,
        func: shim_to_list,
    },
    BifEntry {
        module: "maps",
        function: "size",
        arity: 1,
        cost: 1,
        func: shim_size,
    },
    BifEntry {
        module: "maps",
        function: "is_key",
        arity: 2,
        cost: 1,
        func: shim_is_key,
    },
    // --- Access + update (cost = 1-2) ---
    BifEntry {
        module: "maps",
        function: "get",
        arity: 2,
        cost: 1,
        func: shim_get_2,
    },
    BifEntry {
        module: "maps",
        function: "get",
        arity: 3,
        cost: 1,
        func: shim_get_3,
    },
    BifEntry {
        module: "maps",
        function: "find",
        arity: 2,
        cost: 1,
        func: shim_find,
    },
    BifEntry {
        module: "maps",
        function: "put",
        arity: 3,
        cost: 2,
        func: shim_put,
    },
    BifEntry {
        module: "maps",
        function: "update",
        arity: 3,
        cost: 2,
        func: shim_update,
    },
    BifEntry {
        module: "maps",
        function: "remove",
        arity: 2,
        cost: 2,
        func: shim_remove,
    },
    BifEntry {
        module: "maps",
        function: "take",
        arity: 2,
        cost: 2,
        func: shim_take,
    },
    BifEntry {
        module: "maps",
        function: "without",
        arity: 2,
        cost: 2,
        func: shim_without,
    },
    BifEntry {
        module: "maps",
        function: "with",
        arity: 2,
        cost: 2,
        func: shim_with,
    },
    // --- Iteration (cost = 2) ---
    BifEntry {
        module: "maps",
        function: "keys",
        arity: 1,
        cost: 2,
        func: shim_keys,
    },
    BifEntry {
        module: "maps",
        function: "values",
        arity: 1,
        cost: 2,
        func: shim_values,
    },
    // --- Combination (cost = 3) ---
    BifEntry {
        module: "maps",
        function: "merge",
        arity: 2,
        cost: 3,
        func: shim_merge,
    },
    // --- erts_internal iterator protocol ---
    // Backs maps.beam's iterator/next/to_list and the user-module body of
    // maps:fold/3. With this BIF in place, the maps:fold/3 HO intercept
    // can be dropped so the user-module iterator path runs (its
    // Fun(K, V, Acc) goes through the regular CallFun dispatch path
    // rather than apply_fun, so funs that park on a receive no longer
    // trip apply_fun_interp_fault).
    BifEntry {
        module: "erts_internal",
        function: "map_next",
        arity: 3,
        cost: 2,
        func: shim_map_next_3,
    },
];

fn shim_map_next_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_map_next_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime maps: BIF dispatch table.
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
    pub fn dispatch(&self, bif: BifRef, args: &[Term]) -> Result<Term, Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (maps registry len {})",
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

// ---------------------------------------------------------------------------
// HoBifEntry
// ---------------------------------------------------------------------------

/// A single higher-order BIF registration entry (v0.4 A4).
///
/// Carries metadata only: the HO BIF bodies are generic over `P: BifProcess`
/// (so they can name `P::Ctx<'_>` without type erasure) and Rust `fn`
/// pointers cannot be generic. `HoBifTable::dispatch` matches the registry
/// index to the corresponding generic function via `(function, arity)`.
pub struct HoBifEntry {
    /// The Erlang module (`"maps"`).
    pub module: &'static str,
    /// The function name, e.g. `"map"`.
    pub function: &'static str,
    /// The function arity.
    pub arity: u32,
    /// Reduction cost.
    pub cost: u32,
}

// ---------------------------------------------------------------------------
// HO_BIF_REGISTRY
// ---------------------------------------------------------------------------

/// Higher-order `maps:*` BIF registry (v0.4 A4).
///
/// 5 BIFs: `map/2`, `filter/2`, `fold/3`, `foreach/2`, `filtermap/2`,
/// plus `update_with/{3,4}`. `erts_internal:map_next/3` is now native
/// (see [`crate::erts_internal`]) so a future commit can drop the
/// `fold/3` intercept to let `maps.beam`'s user-module iterator
/// protocol win -- but the c4/g1d supervisor fixtures regress at the
/// reduction-budget layer when the intercept is removed today, so the
/// drop is deferred until that path is profiled.
pub static HO_BIF_REGISTRY: &[HoBifEntry] = &[
    HoBifEntry {
        module: "maps",
        function: "map",
        arity: 2,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "filter",
        arity: 2,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "fold",
        arity: 3,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "foreach",
        arity: 2,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "filtermap",
        arity: 2,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "update_with",
        arity: 3,
        cost: 3,
    },
    HoBifEntry {
        module: "maps",
        function: "update_with",
        arity: 4,
        cost: 3,
    },
];

// ---------------------------------------------------------------------------
// HoBifTable
// ---------------------------------------------------------------------------

/// Runtime dispatch table for higher-order `maps:*` BIFs.
///
/// Built once at VM startup from [`HO_BIF_REGISTRY`]. Maps MFA triples to
/// registry indices. Dispatch is generic over `P: BifProcess` so the BIF
/// body can call `apply_fun` with the `P::Ctx<'_>` context.
#[derive(Clone)]
pub struct HoBifTable {
    /// Maps `(module, function, arity)` -> index into `HO_BIF_REGISTRY`.
    by_mfa: HashMap<(String, String, u32), usize>,
}

impl HoBifTable {
    /// Build the dispatch table from [`HO_BIF_REGISTRY`].
    pub fn new() -> Self {
        let mut by_mfa = HashMap::with_capacity(HO_BIF_REGISTRY.len());
        for (idx, entry) in HO_BIF_REGISTRY.iter().enumerate() {
            let key = (
                entry.module.to_string(),
                entry.function.to_string(),
                entry.arity,
            );
            let prev = by_mfa.insert(key, idx);
            debug_assert!(
                prev.is_none(),
                "duplicate HO BIF for {}:{}/{} at index {idx}",
                entry.module,
                entry.function,
                entry.arity,
            );
        }
        Self { by_mfa }
    }

    /// Look up a higher-order BIF by MFA. Returns the registry index.
    pub fn lookup(&self, module: &str, function: &str, arity: u32) -> Option<usize> {
        let key = (module.to_string(), function.to_string(), arity);
        self.by_mfa.get(&key).copied()
    }

    /// Dispatch a higher-order BIF call.
    ///
    /// Generic over `P` (not `dyn`) so the HO BIF bodies can name
    /// `P::Ctx<'_>`; the interp monomorphizes at the call site. The registry
    /// index is mapped to the corresponding generic function via the entry's
    /// `(function, arity)` -- robust against registry reordering.
    pub fn dispatch<P: BifProcess + ?Sized>(
        &self,
        idx: usize,
        process: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[Term],
    ) -> Result<Term, Exception> {
        let entry = HO_BIF_REGISTRY.get(idx).unwrap_or_else(|| {
            panic!(
                "HoBifTable index {} out of range (HO_BIF_REGISTRY len {})",
                idx,
                HO_BIF_REGISTRY.len()
            )
        });
        match (entry.function, entry.arity) {
            ("map", 2) => maps_map_ho(process, ctx, args),
            ("filter", 2) => maps_filter_ho(process, ctx, args),
            ("fold", 3) => maps_fold_ho(process, ctx, args),
            ("foreach", 2) => maps_foreach_ho(process, ctx, args),
            ("filtermap", 2) => maps_filtermap_ho(process, ctx, args),
            ("update_with", 3) => maps_update_with_3_ho(process, ctx, args),
            ("update_with", 4) => maps_update_with_4_ho(process, ctx, args),
            (f, a) => panic!("unregistered maps HO BIF dispatch: {f}/{a}"),
        }
    }
}

impl Default for HoBifTable {
    fn default() -> Self {
        Self::new()
    }
}
