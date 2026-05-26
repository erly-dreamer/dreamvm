//! BIF registry and runtime dispatch table for `dreamvm-bif-crypto`.
//!
//! [`BIF_REGISTRY`] is a static array of all `crypto:*` BIFs shipped at v0.3.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-lists::dispatch` exactly so the interpreter
//! can hold both registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::hash::bif_hash_2_inner;
use crate::rand::bif_strong_rand_bytes_1_inner;

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.3 BIF function pointer type (matches `dreamvm-bif-erlang`'s shape).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Baseline cost for a one-shot hash BIF. Dominated by ring/keccak internals;
/// this accounts for dispatch overhead on top.
const CRYPTO_HASH_COST: u32 = 10;

/// Baseline cost for `strong_rand_bytes`. OS syscall-backed; higher cost.
const CRYPTO_RAND_COST: u32 = 15;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_hash_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_hash_2_inner(args[0].clone(), args[1].clone())
}

fn shim_strong_rand_bytes_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_strong_rand_bytes_1_inner(args[0].clone())
}

// ---------------------------------------------------------------------------
// BifEntry
// ---------------------------------------------------------------------------

/// A single BIF registration entry (mirrors `dreamvm-bif-erlang::BifEntry`).
pub struct BifEntry {
    /// The Erlang module (`"crypto"`).
    pub module: &'static str,
    /// The function name.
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

/// The v0.3 static BIF registry for `crypto:*`.
///
/// Two BIFs shipped:
/// - `crypto:hash/2` (one-shot hash, six algorithms).
/// - `crypto:strong_rand_bytes/1` (CSPRNG bytes).
///
/// Streaming hash (`hash_init/1`, `hash_update/2`, `hash_final/1`) is deferred;
/// see crate-level documentation for the engineering reason.
pub static BIF_REGISTRY: &[BifEntry] = &[
    BifEntry {
        module: "crypto",
        function: "hash",
        arity: 2,
        cost: CRYPTO_HASH_COST,
        func: shim_hash_2,
    },
    BifEntry {
        module: "crypto",
        function: "strong_rand_bytes",
        arity: 1,
        cost: CRYPTO_RAND_COST,
        func: shim_strong_rand_bytes_1,
    },
];

// ---------------------------------------------------------------------------
// BifTable
// ---------------------------------------------------------------------------

/// The runtime BIF dispatch table for `crypto:*`.
///
/// Built once at VM startup from [`BIF_REGISTRY`]. Maps MFA triples to
/// [`BifRef`] handles.
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// Panics in debug builds if the same MFA appears twice.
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
                "duplicate crypto BIF registration for {}:{}/{} at index {idx}",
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
                "BifRef({}) out of range (crypto registry len {})",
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
