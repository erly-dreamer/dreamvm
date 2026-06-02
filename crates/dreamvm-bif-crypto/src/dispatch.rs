//! BIF registry and runtime dispatch table for `dreamvm-bif-crypto`.
//!
//! [`BIF_REGISTRY`] is a static array of all `crypto:*` BIFs shipped at v0.4 A2.
//! [`BifTable`] is built once at VM startup by walking the registry and
//! indexing entries by MFA (`(module, function, arity)`).
//!
//! Pattern mirrors `dreamvm-bif-lists::dispatch` exactly so the interpreter
//! can hold both registries without a shared trait dependency.

use std::collections::HashMap;

use dreamvm_error::Exception;
use dreamvm_term::{BifRef, BifResolver, Term};
use erly_symbols::Atom;

use crate::hash::{bif_hash_2_inner, bif_hash_xof_3_inner};
use crate::mac::bif_mac_4_inner;
use crate::pbkdf2::bif_pbkdf2_hmac_5_inner;
use crate::rand::bif_strong_rand_bytes_1_inner;
use crate::streaming::{bif_hash_final_1_inner, bif_hash_init_1_inner, bif_hash_update_2_inner};
use crate::supports::{bif_supports_0_inner, bif_supports_1_inner};

// ---------------------------------------------------------------------------
// BifFn
// ---------------------------------------------------------------------------

/// The v0.4 BIF function pointer type (matches `dreamvm-bif-erlang`'s shape).
pub type BifFn = fn(args: &[Term]) -> Result<Term, Exception>;

// ---------------------------------------------------------------------------
// Reduction costs
// ---------------------------------------------------------------------------

/// Baseline cost for a one-shot hash BIF.
const CRYPTO_HASH_COST: u32 = 10;

/// Baseline cost for `hash_xof/3` (same as hash/2 for now).
const CRYPTO_HASH_XOF_COST: u32 = 10;

/// Baseline cost for HMAC (two hash passes over the data).
const CRYPTO_MAC_COST: u32 = 20;

/// Baseline cost for `hash_init` (allocates resource).
const CRYPTO_HASH_INIT_COST: u32 = 5;

/// Baseline cost for `hash_update` (clone + hash chunk).
const CRYPTO_HASH_UPDATE_COST: u32 = 10;

/// Baseline cost for `hash_final` (clone + finalize).
const CRYPTO_HASH_FINAL_COST: u32 = 8;

/// Baseline cost for `strong_rand_bytes`. OS syscall-backed; higher cost.
const CRYPTO_RAND_COST: u32 = 15;

/// Baseline cost for `supports/0` and `supports/1`. Discovery; cheap.
const CRYPTO_SUPPORTS_COST: u32 = 3;

/// Baseline cost for `pbkdf2_hmac/5`. The loop is `iterations` HMAC
/// invocations per output block; charging a flat cost since the per-call
/// overhead dwarfs the loop body for typical key sizes (Phoenix.Token
/// uses 1000 iter / 32-byte key).
const CRYPTO_PBKDF2_HMAC_COST: u32 = 100;

// ---------------------------------------------------------------------------
// Per-arity shims
// ---------------------------------------------------------------------------

fn shim_hash_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_hash_2_inner(args[0].clone(), args[1].clone())
}

fn shim_hash_xof_3(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    bif_hash_xof_3_inner(args[0].clone(), args[1].clone(), args[2].clone())
}

fn shim_mac_4(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    bif_mac_4_inner(
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        args[3].clone(),
    )
}

fn shim_hash_init_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_hash_init_1_inner(args[0].clone())
}

fn shim_hash_update_2(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    bif_hash_update_2_inner(args[0].clone(), args[1].clone())
}

fn shim_hash_final_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_hash_final_1_inner(args[0].clone())
}

fn shim_strong_rand_bytes_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_strong_rand_bytes_1_inner(args[0].clone())
}

fn shim_supports_0(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 0);
    bif_supports_0_inner()
}

fn shim_supports_1(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 1);
    bif_supports_1_inner(args[0].clone())
}

fn shim_pbkdf2_hmac_5(args: &[Term]) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 5);
    bif_pbkdf2_hmac_5_inner(
        args[0].clone(),
        args[1].clone(),
        args[2].clone(),
        args[3].clone(),
        args[4].clone(),
    )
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

/// The v0.4 A2 static BIF registry for `crypto:*`.
///
/// BIFs shipped:
/// - `crypto:hash/2` -- one-shot hash; 14 algorithms.
/// - `crypto:hash_xof/3` -- XOF hash (shake128, shake256); variable output.
/// - `crypto:mac/4` -- HMAC over any supported hash algorithm.
/// - `crypto:hash_init/1` -- start a streaming hash accumulator.
/// - `crypto:hash_update/2` -- feed data into a streaming hash.
/// - `crypto:hash_final/1` -- finalize a streaming hash and return the digest.
/// - `crypto:strong_rand_bytes/1` -- CSPRNG bytes.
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
        function: "hash_xof",
        arity: 3,
        cost: CRYPTO_HASH_XOF_COST,
        func: shim_hash_xof_3,
    },
    BifEntry {
        module: "crypto",
        function: "mac",
        arity: 4,
        cost: CRYPTO_MAC_COST,
        func: shim_mac_4,
    },
    BifEntry {
        module: "crypto",
        function: "hash_init",
        arity: 1,
        cost: CRYPTO_HASH_INIT_COST,
        func: shim_hash_init_1,
    },
    BifEntry {
        module: "crypto",
        function: "hash_update",
        arity: 2,
        cost: CRYPTO_HASH_UPDATE_COST,
        func: shim_hash_update_2,
    },
    BifEntry {
        module: "crypto",
        function: "hash_final",
        arity: 1,
        cost: CRYPTO_HASH_FINAL_COST,
        func: shim_hash_final_1,
    },
    BifEntry {
        module: "crypto",
        function: "strong_rand_bytes",
        arity: 1,
        cost: CRYPTO_RAND_COST,
        func: shim_strong_rand_bytes_1,
    },
    // crypto:supports/0 + supports/1 -- TLS-1.3 discovery surface.
    // Required by ssl:versions/0 which Bandit invokes during HTTPS
    // endpoint setup. See `supports.rs` for the TLS-1.3 gate atoms.
    BifEntry {
        module: "crypto",
        function: "supports",
        arity: 0,
        cost: CRYPTO_SUPPORTS_COST,
        func: shim_supports_0,
    },
    BifEntry {
        module: "crypto",
        function: "supports",
        arity: 1,
        cost: CRYPTO_SUPPORTS_COST,
        func: shim_supports_1,
    },
    BifEntry {
        module: "crypto",
        function: "pbkdf2_hmac",
        arity: 5,
        cost: CRYPTO_PBKDF2_HMAC_COST,
        func: shim_pbkdf2_hmac_5,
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
