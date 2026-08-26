//! BIF registry and runtime dispatch table for `dreamvm-bif-password`.
//!
//! `BIF_REGISTRY` is the default static array of community-NIF-stub MFAs DREAM
//! intercepts (the `Elixir.Bcrypt.Base:*` and `Elixir.Argon2.Base:*` NIF
//! kernels). `BifTable` is built once at VM startup by walking the registry and
//! indexing entries by MFA `(module, function, arity)`. Selected stateless
//! builds use lexical macro inventory instead.
//!
//! Pattern mirrors `dreamvm-bif-crypto::dispatch` exactly so the interpreter
//! can hold this registry alongside the others (it is merged into the
//! aggregate `dreamvm-bif-erlang::BifTable` in `dreamvm::build_bif_table`).
//! The bodies are authored with the `#[bif]` macro; the shims are
//! the macro-generated registry adapters.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::collections::HashMap;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{BifRef, BifResolver, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
pub use dreamvm_error::BifFn;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::nif::{
    bif_argon2_encodedlen_nif_6_shim, bif_argon2_error_nif_1_shim, bif_argon2_hash_nif_10_shim,
    bif_argon2_verify_nif_3_shim, bif_bcrypt_checkpass_nif_2_shim, bif_bcrypt_gensalt_nif_3_shim,
    bif_bcrypt_hash_nif_2_shim,
};

/// A single BIF registration entry (mirrors `dreamvm-bif-crypto::BifEntry`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifEntry {
    /// The Erlang module (the Elixir NIF-stub module atom, e.g.
    /// `"Elixir.Bcrypt.Base"`).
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

/// The static BIF registry for the intercepted password-NIF kernels.
///
/// Each entry's MFA is pinned empirically against the real hex packages.
/// See [`crate::nif`] for the citations (`ErlNifFunc` tables and `ERL_NIF_INIT`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub static BIF_REGISTRY: &[BifEntry] = &[
    // :bcrypt_elixir 3.3.2 -- Elixir.Bcrypt.Base (c_src/bcrypt_nif.c).
    BifEntry {
        module: "Elixir.Bcrypt.Base",
        function: "gensalt_nif",
        arity: 3,
        cost: 10,
        func: bif_bcrypt_gensalt_nif_3_shim,
    },
    BifEntry {
        module: "Elixir.Bcrypt.Base",
        function: "hash_nif",
        arity: 2,
        cost: 100,
        func: bif_bcrypt_hash_nif_2_shim,
    },
    BifEntry {
        module: "Elixir.Bcrypt.Base",
        function: "checkpass_nif",
        arity: 2,
        cost: 100,
        func: bif_bcrypt_checkpass_nif_2_shim,
    },
    // :argon2_elixir 4.1.3 -- Elixir.Argon2.Base (c_src/argon2_nif.c).
    BifEntry {
        module: "Elixir.Argon2.Base",
        function: "hash_nif",
        arity: 10,
        cost: 300,
        func: bif_argon2_hash_nif_10_shim,
    },
    BifEntry {
        module: "Elixir.Argon2.Base",
        function: "verify_nif",
        arity: 3,
        cost: 300,
        func: bif_argon2_verify_nif_3_shim,
    },
    BifEntry {
        module: "Elixir.Argon2.Base",
        function: "error_nif",
        arity: 1,
        cost: 5,
        func: bif_argon2_error_nif_1_shim,
    },
    BifEntry {
        module: "Elixir.Argon2.Base",
        function: "encodedlen_nif",
        arity: 6,
        cost: 5,
        func: bif_argon2_encodedlen_nif_6_shim,
    },
];

/// The runtime BIF dispatch table for the password-NIF kernels.
///
/// Built once at VM startup from [`BIF_REGISTRY`]; maps MFA triples to
/// [`BifRef`] handles.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub struct BifTable {
    by_mfa: HashMap<(String, String, u32), BifRef>,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl BifTable {
    /// Build the dispatch table from [`BIF_REGISTRY`].
    ///
    /// # Panics
    ///
    /// Panics in debug builds if the same MFA appears twice in the registry.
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
                "duplicate password BIF registration for {}:{}/{} at index {idx}",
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
    /// Returns the [`Exception`](dreamvm_error::Exception) the BIF body
    /// raised. Every kernel here rejects a malformed argument with
    /// `error:badarg`; a wrong password is a normal return value, not an
    /// error.
    ///
    /// # Panics
    ///
    /// Panics if `bif` does not index a [`BifEntry`] in [`BIF_REGISTRY`].
    pub fn dispatch(
        &self,
        bif: BifRef,
        args: &[Term],
    ) -> Result<dreamvm_error::NativeOutcome, dreamvm_error::Exception> {
        let entry = BIF_REGISTRY.get(bif.index() as usize).unwrap_or_else(|| {
            panic!(
                "BifRef({}) out of range (password registry len {})",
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

/// The community password-wrapper modules the dispatch-level intercept scopes
/// itself to. The interp's `try_intercept_password_nif` uses this set as a fast
/// gate: a call into one of these modules whose MFA is a registered kernel
/// (`BIF_REGISTRY`) routes to the native BIF; any OTHER function in the module
/// (the wrappers' ordinary Elixir helpers: `gen_salt/2`, `hash_password/2`,
/// `hash/3`, the whole all-bytecode `Pbkdf2.Base` surface) falls through to run
/// as normal bytecode. The wrappers' LOCAL calls into the actual NIF stubs are
/// served natively by the IR lower pass (`nif_start` -> `NifStartBifIntercept`
/// for any MFA with a registered BIF), so the real `:bcrypt_elixir` /
/// `:argon2_elixir` / `:pbkdf2_elixir` packages run end-to-end.
///
/// `Elixir.Pbkdf2.Base` is pure Elixir over `:crypto` (no NIF); it is listed so
/// the gate documents the full recognised-wrapper set, though for it every MFA
/// simply falls through.
pub const PASSWORD_NIF_MODULES: &[&str] = &[
    "Elixir.Bcrypt.Base",
    "Elixir.Argon2.Base",
    "Elixir.Pbkdf2.Base",
];
