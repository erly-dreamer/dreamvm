//! BIF registry and runtime dispatch table for `dreamvm-bif-maps`.
//!
//! `BIF_REGISTRY` contains the default pure native map operations. The
//! selected stateless composition uses lexical macro inventory instead.
//! [`HO_BIF_REGISTRY`] contains operations that invoke a callback through a
//! resumable [`BifProcess`] continuation.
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
use dreamvm_term::Term;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{BifRef, BifResolver};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::access::{
    maps_find_shim, maps_get_2_shim, maps_get_3_shim, maps_put_shim, maps_remove_shim,
    maps_take_shim, maps_update_shim, maps_with_shim, maps_without_shim,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::combination::maps_merge_shim;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::construction::{
    maps_from_keys_shim, maps_from_list_shim, maps_is_key_shim, maps_new_shim, maps_size_shim,
    maps_to_list_shim,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::erts_internal::{bif_map_next_shim, bif_mc_iterator_shim, bif_mc_refill_shim};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::higher_order::maps_iterator_2_fun_ho;
use crate::higher_order::{
    maps_intersect_with_3_ho, maps_merge_with_3_ho, maps_update_with_3_ho, maps_update_with_4_ho,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::iteration::{maps_iterator_1_shim, maps_iterator_2_shim, maps_next_shim};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::iteration::{maps_keys_shim, maps_values_shim};
use dreamvm_error::NativeOutcome;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The BIF function pointer type (mirrors `dreamvm-bif-erlang`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Static registry of pure native `maps:*` operations across construction and
/// sizing, access and update, iteration, combination, and the
/// `erts_internal` iterator protocol. Entries are ordered by module, function,
/// then arity.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static BIF_REGISTRY: &[BifEntry] = &[
    // --- Construction + size (cost = 1-3) ---
    BifEntry {
        module: "maps",
        function: "new",
        arity: 0,
        cost: 1,
        func: maps_new_shim,
    },
    BifEntry {
        module: "maps",
        function: "from_list",
        arity: 1,
        cost: 3,
        func: maps_from_list_shim,
    },
    BifEntry {
        module: "maps",
        function: "from_keys",
        arity: 2,
        cost: 3,
        func: maps_from_keys_shim,
    },
    BifEntry {
        module: "maps",
        function: "to_list",
        arity: 1,
        cost: 2,
        func: maps_to_list_shim,
    },
    BifEntry {
        module: "maps",
        function: "size",
        arity: 1,
        cost: 1,
        func: maps_size_shim,
    },
    BifEntry {
        module: "maps",
        function: "is_key",
        arity: 2,
        cost: 1,
        func: maps_is_key_shim,
    },
    // --- Access + update (cost = 1-2) ---
    BifEntry {
        module: "maps",
        function: "get",
        arity: 2,
        cost: 1,
        func: maps_get_2_shim,
    },
    BifEntry {
        module: "maps",
        function: "get",
        arity: 3,
        cost: 1,
        func: maps_get_3_shim,
    },
    BifEntry {
        module: "maps",
        function: "find",
        arity: 2,
        cost: 1,
        func: maps_find_shim,
    },
    BifEntry {
        module: "maps",
        function: "put",
        arity: 3,
        cost: 2,
        func: maps_put_shim,
    },
    BifEntry {
        module: "maps",
        function: "update",
        arity: 3,
        cost: 2,
        func: maps_update_shim,
    },
    BifEntry {
        module: "maps",
        function: "remove",
        arity: 2,
        cost: 2,
        func: maps_remove_shim,
    },
    BifEntry {
        module: "maps",
        function: "take",
        arity: 2,
        cost: 2,
        func: maps_take_shim,
    },
    BifEntry {
        module: "maps",
        function: "without",
        arity: 2,
        cost: 2,
        func: maps_without_shim,
    },
    BifEntry {
        module: "maps",
        function: "with",
        arity: 2,
        cost: 2,
        func: maps_with_shim,
    },
    // --- Iteration (cost = 2) ---
    BifEntry {
        module: "maps",
        function: "keys",
        arity: 1,
        cost: 2,
        func: maps_keys_shim,
    },
    BifEntry {
        module: "maps",
        function: "values",
        arity: 1,
        cost: 2,
        func: maps_values_shim,
    },
    // iterator/1: undefined-order iterator (returns [0 | Map]).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "maps",
        function: "iterator",
        arity: 1,
        cost: 2,
        func: maps_iterator_1_shim,
    },
    // iterator/2: ordered/reversed/undefined-order iterator (non-fun Order).
    // Fun-Order is handled via HoBifTable (maps_iterator_2_fun_ho).
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "maps",
        function: "iterator",
        arity: 2,
        cost: 3,
        func: maps_iterator_2_shim,
    },
    // next/1: advance an iterator one step.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "maps",
        function: "next",
        arity: 1,
        cost: 2,
        func: maps_next_shim,
    },
    // --- Combination (cost = 3) ---
    BifEntry {
        module: "maps",
        function: "merge",
        arity: 2,
        cost: 3,
        func: maps_merge_shim,
    },
    // --- erts_internal iterator protocol ---
    // Backs maps.beam's iterator/next/to_list and the user-module body of
    // maps:fold/3. The maps:fold/3 HO intercept is DROPPED (see
    // HO_BIF_REGISTRY below) -- the user-module body runs via this
    // primitive, its Fun(K, V, Acc) calls go through the regular CallFun
    // dispatch path (not apply_fun), so funs that park on a receive no
    // longer trip apply_fun_interp_fault.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "erts_internal",
        function: "map_next",
        arity: 3,
        cost: 2,
        func: bif_map_next_shim,
    },
    // Map-comprehension iterator helpers (OTP 26+). Compiler-generated
    // code for `[ ... || K := V <- Map ]` calls mc_iterator/1 at entry
    // and mc_refill/1 inside the recursive lambda. Both delegate to
    // map_next/3.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "erts_internal",
        function: "mc_iterator",
        arity: 1,
        cost: 1,
        func: bif_mc_iterator_shim,
    },
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    BifEntry {
        module: "erts_internal",
        function: "mc_refill",
        arity: 1,
        cost: 1,
        func: bif_mc_refill_shim,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime maps: BIF dispatch table.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. API mirrors
/// `dreamvm-bif-erlang::BifTable` exactly.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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
    ///
    /// # Errors
    ///
    /// Returns `Err` with the [`dreamvm_error::Exception`] the resolved BIF
    /// raised (a `NativeOutcome::Except`, e.g. `badarg` for a malformed
    /// argument): the same exception `maps:<function>/<arity>` would raise
    /// on real BEAM for that input. Any other outcome is forwarded as `Ok`.
    ///
    /// # Panics
    ///
    /// Panics if `bif` is not a valid index into [`BIF_REGISTRY`].
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (maps registry len {})",
                bif.index(),
                BIF_REGISTRY.len()
            )
        });
        match (entry.func)(args) {
            dreamvm_error::NativeOutcome::Except(e) => Err(e),
            other => Ok(other),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Default for BifTable {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BifResolver for BifTable {
    fn resolve_bif(&self, module: &Atom, function: &Atom, arity: u32) -> Option<BifRef> {
        self.lookup(module.as_str(), function.as_str(), arity)
    }
}

// ---------------------------------------------------------------------------
// HoBifEntry
// ---------------------------------------------------------------------------

/// A single higher-order BIF registration entry.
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

/// Higher-order `maps:*` BIF registry.
///
/// `update_with/{3,4}` remain native (single-key, no iterator fallthrough),
/// alongside `merge_with/3`, `intersect_with/3`, and `iterator/2` with a fun
/// comparator. Interpreter processes use resumable closure entry; process
/// stubs fall back to synchronous `apply_fun`.
pub static HO_BIF_REGISTRY: &[HoBifEntry] = &[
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
    HoBifEntry {
        module: "maps",
        function: "merge_with",
        arity: 3,
        cost: 5,
    },
    HoBifEntry {
        module: "maps",
        function: "intersect_with",
        arity: 3,
        cost: 5,
    },
    // iterator/2 with fun-comparator Order. Note: iterator/2 with atom Order
    // (undefined/ordered/reversed) is in BIF_REGISTRY as a pure BIF.
    // The interp must check if Order is a fun and route here vs BIF_REGISTRY.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    HoBifEntry {
        module: "maps",
        function: "iterator",
        arity: 2,
        cost: 5,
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

    /// Iterate the exact higher-order MFA surface admitted by this table.
    ///
    /// The order follows the table's private hash index and is unspecified.
    /// Consumers assigning persistent positions must sort canonical identities.
    #[doc(hidden)]
    pub fn iter_native_mfas(&self) -> impl Iterator<Item = (&str, &str, u32)> + '_ {
        self.by_mfa
            .keys()
            .map(|(module, function, arity)| (module.as_str(), function.as_str(), *arity))
    }

    /// Dispatch a higher-order BIF call.
    ///
    /// Returns [`NativeOutcome`] so the caller (the interpreter dispatch site)
    /// can handle both synchronous results ([`NativeOutcome::Return`]) and the
    /// trap-and-resume path ([`NativeOutcome::ApplyFunCall`]).
    ///
    /// Generic over `P` rather than `dyn` so the higher-order BIF bodies can
    /// name `P::Ctx<'_>`; the interpreter monomorphizes at the call site. The
    /// registry index is mapped to the corresponding generic function via the
    /// entry's `(function, arity)`, so registry reordering does not change
    /// dispatch.
    ///
    /// # Errors
    ///
    /// Returns `Err` with the [`Exception`] the resolved higher-order BIF (or
    /// the user fun it invokes via `apply_fun`) raised, matching what
    /// `maps:<function>/<arity>` would raise for the same input on real
    /// BEAM (for example `badarg` for a malformed map, or an exception the
    /// caller's fun itself threw).
    ///
    /// # Panics
    ///
    /// Panics if `idx` is out of range for [`HO_BIF_REGISTRY`], or names a
    /// `(function, arity)` pair with no dispatch arm.
    pub fn dispatch<P: BifProcess + ?Sized>(
        &self,
        idx: usize,
        process: &mut P,
        ctx: Option<&mut P::Ctx<'_>>,
        args: &[Term],
    ) -> Result<NativeOutcome, Exception> {
        let entry = HO_BIF_REGISTRY.get(idx).unwrap_or_else(|| {
            panic!(
                "HoBifTable index {} out of range (HO_BIF_REGISTRY len {})",
                idx,
                HO_BIF_REGISTRY.len()
            )
        });
        match (entry.function, entry.arity) {
            // map/2, filter/2, fold/3, foreach/2, filtermap/2: intercepts
            // dropped (run through maps.beam's user-module body via
            // erts_internal:map_next/3 -- no apply_fun barrier).
            ("update_with", 3) => maps_update_with_3_ho(process, ctx, args),
            ("update_with", 4) => maps_update_with_4_ho(process, ctx, args),
            ("merge_with", 3) => maps_merge_with_3_ho(process, ctx, args),
            ("intersect_with", 3) => maps_intersect_with_3_ho(process, ctx, args),
            #[cfg(not(feature = "term-heap-kernel-migration"))]
            ("iterator", 2) => maps_iterator_2_fun_ho(process, ctx, args),
            (f, a) => panic!("unregistered maps HO BIF dispatch: {f}/{a}"),
        }
    }
}

impl Default for HoBifTable {
    fn default() -> Self {
        Self::new()
    }
}
