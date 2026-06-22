//! `crypto:hash_init/1`, `crypto:hash_update/2`, `crypto:hash_final/1` --
//! streaming hash via `Repr::Resource`.
//!
//! ## OTP semantics
//!
//! ```erlang
//! State0 = crypto:hash_init(sha256),
//! State1 = crypto:hash_update(State0, <<"hello ">>),
//! State2 = crypto:hash_update(State1, <<"world">>),
//! Digest = crypto:hash_final(State2).
//! %% Digest == crypto:hash(sha256, <<"hello world">>)
//! ```
//!
//! OTP source: `lib/crypto/src/crypto.erl:hash_init/1`, `hash_update/2`,
//!             `hash_final/1`.
//! C NIF:      `lib/crypto/c_src/hash.c:hash_init_nif`, `hash_update_nif`,
//!             `hash_final_nif`.
//!
//! ## BEAM semantics for state terms
//!
//! The `State` returned by `hash_init` and `hash_update` is an opaque BEAM
//! term wrapping a `Repr::Resource(ResourceRef)`. Resources compare by identity
//! (`=:=` is pointer equality). They cannot be serialised across ETF or node
//! boundaries.
//!
//! ## Copy-on-update
//!
//! BEAM terms are purely functional: passing `State` to two different
//! `hash_update` calls produces two independent new states from the same
//! starting point. DREAM achieves this by cloning the inner hasher before
//! each `update` call (all concrete types in `HashStateInner` are `Clone`).
//!
//! ## Typed downcast from ResourceRef
//!
//! `ResourceRef` holds `Arc<dyn ErasedResource>`. Typed downcast uses
//! `ErasedResource::as_any` (added in A2) which returns `&dyn Any`,
//! enabling `Any::downcast_ref::<HashStateResource>()`.
//!
//! OTP analog: `enif_get_resource` in `erl_nif.c` -- typed downcast from
//! an opaque NIF resource term to the concrete resource type.
//!
//! ## Supported algorithms
//!
//! Fixed-length set as `crypto:hash/2` plus SHAKE128/SHAKE256 (XOF).
//! XOF states must be finalized via `hash_final_xof/2`; calling
//! `hash_final/1` on a XOF state raises `error:badarg`.
//! Fixed-length states may not be passed to `hash_final_xof/2`.
//!
//! OTP source: `lib/crypto/src/crypto.erl:hash_final_xof/2`,
//!             `lib/crypto/c_src/hash.c:hash_final_xof_nif`.
//! Length in `hash_final_xof/2` is in BITS (same as `hash_xof/3`).
//! OTP verified: `len>>3` bytes produced per `EVP_DigestFinalXOF`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use blake2::{Blake2b512, Blake2s256};
use digest::Digest;
use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, ReprOwned, ReprView, ResourceRef, Term};
use md4::Md4;
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

use crate::hash::atom_badarg;

// ---------------------------------------------------------------------------
// SHA-1 shim (ring::digest does not implement the RustCrypto Digest trait)
// ---------------------------------------------------------------------------

/// Cloneable accumulator wrapping `ring::digest::Context` for SHA-1.
///
/// `ring::digest::Context` is `Clone` (ring 0.17).
#[derive(Clone)]
pub(crate) struct RingSha1Ctx {
    ctx: ring::digest::Context,
}

impl RingSha1Ctx {
    fn new() -> Self {
        Self {
            ctx: ring::digest::Context::new(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY),
        }
    }

    fn update(&mut self, data: &[u8]) {
        self.ctx.update(data);
    }

    fn finalize(self) -> Vec<u8> {
        self.ctx.finish().as_ref().to_vec()
    }
}

// ---------------------------------------------------------------------------
// HashStateInner -- enum over concrete hasher types
// ---------------------------------------------------------------------------

/// Enum over concrete hasher types for type-safe Clone + Send + Sync.
///
/// An enum avoids the need for unsafe transmute when re-boxing a cloned
/// `Box<dyn DynDigest>` back to `Box<dyn DynDigest + Send + Sync>`. This is
/// the 17-variant fixed-length algorithm set (14 from v0.4 + blake2b/blake2s
/// added in v0.6 + md4). Every variant must also be reachable from
/// `crypto:hash_init/1` and advertised by `crypto:supports(hashs)` -- a
/// digest in the one-shot set that the streaming path cannot start is an
/// observable OTP divergence (OTP's `hash_init` accepts every
/// `hash_algorithm()`, including `md4`).
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub(crate) enum HashStateInner {
    Sha1(RingSha1Ctx),
    Sha224(Sha224),
    Sha256(Sha256),
    Sha384(Sha384),
    Sha512(Sha512),
    Sha512_224(Sha512_224),
    Sha512_256(Sha512_256),
    Sha3_224(Sha3_224),
    Sha3_256(Sha3_256),
    Sha3_384(Sha3_384),
    Sha3_512(Sha3_512),
    Ripemd160(Ripemd160),
    Sm3(Sm3),
    Md5(Md5),
    Md4(Md4),
    Blake2b512(Blake2b512),
    Blake2s256(Blake2s256),
}

impl HashStateInner {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha1(h) => h.update(data),
            Self::Sha224(h) => Digest::update(h, data),
            Self::Sha256(h) => Digest::update(h, data),
            Self::Sha384(h) => Digest::update(h, data),
            Self::Sha512(h) => Digest::update(h, data),
            Self::Sha512_224(h) => Digest::update(h, data),
            Self::Sha512_256(h) => Digest::update(h, data),
            Self::Sha3_224(h) => Digest::update(h, data),
            Self::Sha3_256(h) => Digest::update(h, data),
            Self::Sha3_384(h) => Digest::update(h, data),
            Self::Sha3_512(h) => Digest::update(h, data),
            Self::Ripemd160(h) => Digest::update(h, data),
            Self::Sm3(h) => Digest::update(h, data),
            Self::Md5(h) => Digest::update(h, data),
            Self::Md4(h) => Digest::update(h, data),
            Self::Blake2b512(h) => Digest::update(h, data),
            Self::Blake2s256(h) => Digest::update(h, data),
        }
    }

    fn finalize(self) -> Vec<u8> {
        match self {
            Self::Sha1(h) => h.finalize(),
            Self::Sha224(h) => Digest::finalize(h).to_vec(),
            Self::Sha256(h) => Digest::finalize(h).to_vec(),
            Self::Sha384(h) => Digest::finalize(h).to_vec(),
            Self::Sha512(h) => Digest::finalize(h).to_vec(),
            Self::Sha512_224(h) => Digest::finalize(h).to_vec(),
            Self::Sha512_256(h) => Digest::finalize(h).to_vec(),
            Self::Sha3_224(h) => Digest::finalize(h).to_vec(),
            Self::Sha3_256(h) => Digest::finalize(h).to_vec(),
            Self::Sha3_384(h) => Digest::finalize(h).to_vec(),
            Self::Sha3_512(h) => Digest::finalize(h).to_vec(),
            Self::Ripemd160(h) => Digest::finalize(h).to_vec(),
            Self::Sm3(h) => Digest::finalize(h).to_vec(),
            Self::Md5(h) => Digest::finalize(h).to_vec(),
            Self::Md4(h) => Digest::finalize(h).to_vec(),
            Self::Blake2b512(h) => Digest::finalize(h).to_vec(),
            Self::Blake2s256(h) => Digest::finalize(h).to_vec(),
        }
    }
}

// ---------------------------------------------------------------------------
// XofStateInner -- enum over XOF (extendable-output) hasher types
// ---------------------------------------------------------------------------

/// Enum over XOF hasher types (SHAKE128, SHAKE256) for streaming XOF.
///
/// XOF states are finalized via `hash_final_xof/2`; `hash_final/1` on an XOF
/// state raises `error:badarg` (the OTP NIF distinguishes state types).
#[derive(Clone)]
pub(crate) enum XofStateInner {
    Shake128(Shake128),
    Shake256(Shake256),
}

impl XofStateInner {
    fn update(&mut self, data: &[u8]) {
        use sha3::digest::Update;
        match self {
            Self::Shake128(h) => Update::update(h, data),
            Self::Shake256(h) => Update::update(h, data),
        }
    }

    /// Finalize and produce `out_bits / 8` bytes (length is in bits, OTP semantics).
    fn finalize_xof(self, out_bits: usize) -> Vec<u8> {
        use sha3::digest::ExtendableOutput;
        let out_len = out_bits / 8;
        match self {
            Self::Shake128(h) => h.finalize_boxed(out_len).to_vec(),
            Self::Shake256(h) => h.finalize_boxed(out_len).to_vec(),
        }
    }
}

// ---------------------------------------------------------------------------
// HashOrXofInner -- union type for the two state classes
// ---------------------------------------------------------------------------

/// Holds either a fixed-length hash state or a XOF state.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub(crate) enum HashOrXofInner {
    Fixed(HashStateInner),
    Xof(XofStateInner),
}

impl HashOrXofInner {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Fixed(h) => h.update(data),
            Self::Xof(x) => x.update(data),
        }
    }
}

// ---------------------------------------------------------------------------
// HashStateResource -- implements ErasedResource directly
// ---------------------------------------------------------------------------

/// The streaming hash state stored as a `Repr::Resource` term.
///
/// Implements `ErasedResource` directly (rather than going through
/// `Resource<T>`) so that `as_any()` returns `self` as `&dyn Any`, enabling
/// typed downcast from a `ResourceRef` in `hash_update`/`hash_final`.
///
/// Holds either a fixed-length `HashStateInner` or a XOF `XofStateInner`
/// so a single resource type covers both `hash_final/1` and `hash_final_xof/2`.
///
/// Copy-on-update: `clone_and_update` clones the inner state and returns a
/// new `Arc<HashStateResource>`, leaving `self` unchanged.
pub(crate) struct HashStateResource {
    state: Mutex<Option<HashOrXofInner>>,
}

impl HashStateResource {
    fn new(inner: HashOrXofInner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(inner)),
        })
    }

    fn new_fixed(inner: HashStateInner) -> Arc<Self> {
        Self::new(HashOrXofInner::Fixed(inner))
    }

    fn new_xof(inner: XofStateInner) -> Arc<Self> {
        Self::new(HashOrXofInner::Xof(inner))
    }

    /// Clone the inner state, apply `data`, and return a new Arc.
    ///
    /// A stale handle (the resource was force-closed by the resource
    /// subsystem's GC / explicit-close path, so the inner `Option` is `None`)
    /// raises `error:badarg`, never a VM crash -- matching the sibling
    /// `CipherStateResource::update` and OTP's behaviour when a NIF is invoked
    /// with a released resource handle.
    fn clone_and_update(&self, data: &[u8]) -> Result<Arc<Self>, Exception> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .as_ref()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        let mut cloned = inner.clone();
        cloned.update(data);
        Ok(Self::new(cloned))
    }

    /// Clone the fixed-length inner state and finalize.
    /// Returns `Err(badarg)` if the inner state is XOF, or if the handle is
    /// stale (force-closed) -- never a VM crash, matching OTP.
    fn finalize_cloned(&self) -> Result<Vec<u8>, Exception> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .as_ref()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        match inner {
            HashOrXofInner::Fixed(h) => Ok(h.clone().finalize()),
            HashOrXofInner::Xof(_) => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    /// Clone the XOF inner state and finalize with `out_bits` bits of output.
    /// Returns `Err(badarg)` if the inner state is fixed-length, or if the
    /// handle is stale (force-closed) -- never a VM crash, matching OTP.
    fn finalize_xof_cloned(&self, out_bits: usize) -> Result<Vec<u8>, Exception> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .as_ref()
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
        match inner {
            HashOrXofInner::Xof(x) => Ok(x.clone().finalize_xof(out_bits)),
            HashOrXofInner::Fixed(_) => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    /// Produce a `ResourceRef` from this `Arc<HashStateResource>`.
    fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
        let erased: Arc<dyn ErasedResource> = self;
        ResourceRef::from_erased(erased, std::any::type_name::<HashStateResource>())
    }
}

impl ErasedResource for HashStateResource {
    fn is_closed(&self) -> bool {
        self.state.lock().map(|g| g.is_none()).unwrap_or(true)
    }

    fn force_close(&self) {
        if let Ok(mut g) = self.state.lock() {
            let _ = g.take();
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

// ---------------------------------------------------------------------------
// Typed downcast
// ---------------------------------------------------------------------------

/// Downcast a `ResourceRef` to `&HashStateResource` via `ErasedResource::as_any`.
///
/// Returns `Err(badarg)` if the type_name does not match or the `Any` downcast
/// fails (both indicate the caller passed a non-hash-state resource term).
///
/// OTP analog: `enif_get_resource` in `erl_nif.c`.
fn downcast_hash_resource_ref(resource_ref: &ResourceRef) -> Result<&HashStateResource, Exception> {
    let expected = std::any::type_name::<HashStateResource>();
    if resource_ref.type_name() != expected {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let any_ref: &dyn Any = resource_ref.as_erased_any();
    any_ref
        .downcast_ref::<HashStateResource>()
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))
}

// ---------------------------------------------------------------------------
// BIF bodies
// ---------------------------------------------------------------------------

/// `crypto:hash_init(Algorithm) -> HashState`
///
/// Returns an opaque state term (`Repr::Resource`) wrapping the initial
/// accumulator for `Algorithm`. Accepts both fixed-length and XOF (SHAKE)
/// algorithms. XOF states must be finalized via `hash_final_xof/2`.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_init/1`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_init_nif`
///
/// Raises `error:badarg` for unknown algorithms (OTP 29.0.1 parity).
/// Raises `error:badarg` if Algorithm is not an atom.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_init", arity = 1, cost = 10)]
pub fn bif_hash_init_1(algo: Term) -> Result<Term, Exception> {
    match algo.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            // SHA-1 (canonical -- and only -- OTP atom: `sha`).
            "sha" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha1(RingSha1Ctx::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            // `sha1` is NOT an OTP digest atom -- OTP raises error:badarg
            // "Bad digest type" (`lib/crypto/c_src/hash.c:175`; probed live
            // against OTP 29.0.1). Reject the former DREAM alias with badarg
            // (the unknown-atom fallback also raises badarg, per OTP 29.0.1).
            "sha1" => Err(Exception::error(Term::atom(atom_badarg().clone()))),
            "sha224" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha224(Sha224::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha256" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha256(Sha256::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha384" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha384(Sha384::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha512" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha512(Sha512::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha512_224" => {
                let arc =
                    HashStateResource::new_fixed(HashStateInner::Sha512_224(Sha512_224::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha512_256" => {
                let arc =
                    HashStateResource::new_fixed(HashStateInner::Sha512_256(Sha512_256::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha3_224" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha3_224(Sha3_224::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha3_256" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha3_256(Sha3_256::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha3_384" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha3_384(Sha3_384::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sha3_512" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sha3_512(Sha3_512::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "ripemd160" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Ripemd160(Ripemd160::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "sm3" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Sm3(Sm3::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "md5" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Md5(Md5::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            // md4 is a `compatibility_only_hash()` in OTP but `hash_init/1`
            // still accepts it (OTP source: hash_init_nif handles every
            // `hash_algorithm()`). It is in DREAM's one-shot `crypto:hash/2`
            // set and advertised by `crypto:supports(hashs)`, so streaming it
            // must work too; previously this fell through to `notsup`.
            "md4" => {
                let arc = HashStateResource::new_fixed(HashStateInner::Md4(Md4::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "blake2b" => {
                let arc =
                    HashStateResource::new_fixed(HashStateInner::Blake2b512(Blake2b512::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "blake2s" => {
                let arc =
                    HashStateResource::new_fixed(HashStateInner::Blake2s256(Blake2s256::new()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            // XOF algorithms: hash_init/1 also accepts them per OTP source.
            // The state is finalized via hash_final_xof/2, not hash_final/1.
            // OTP source: hash_init_nif handles any hash_algorithm() including xof.
            "shake128" => {
                let arc = HashStateResource::new_xof(XofStateInner::Shake128(Shake128::default()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            "shake256" => {
                let arc = HashStateResource::new_xof(XofStateInner::Shake256(Shake256::default()));
                Ok(Term::resource(arc.into_resource_ref()))
            }
            // Unknown algorithm atom: badarg, matching OTP 29.0.1.
            // OTP: `crypto:hash_init(unknown_algo)` raises
            // `error:{badarg,{"hash.c",175},"Bad digest type"}` (probed live).
            // OTP source: `lib/crypto/c_src/hash.c:175`, get_digest_type() fail.
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        },
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// `crypto:hash_update(State, Data) -> NewState`
///
/// Feed `Data` into the hash accumulator. Returns a new state term; the
/// original `State` is unchanged (copy-on-update semantics).
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_update/2`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_update_nif`
///
/// Raises `error:badarg` if State is not a hash resource or Data is not binary.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_update", arity = 2, cost = 10)]
pub fn bif_hash_update_2(state: Term, data: Term) -> Result<Term, Exception> {
    let data_bytes = crate::hash::flatten_iodata(&data)?;

    let resource_ref = match state.view() {
        ReprView::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let hash_state = downcast_hash_resource_ref(resource_ref)?;
    let new_arc = hash_state.clone_and_update(&data_bytes)?;
    Ok(Term::resource(new_arc.into_resource_ref()))
}

/// `crypto:hash_final(State) -> Digest`
///
/// Finalise the hash computation and return the digest binary.
/// Only valid for fixed-length states; raises `error:badarg` for XOF states
/// (which must use `hash_final_xof/2`).
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_final/1`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_final_nif`
///
/// Raises `error:badarg` if State is not a hash resource or is a XOF state.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_final", arity = 1, cost = 10)]
pub fn bif_hash_final_1(state: Term) -> Result<Term, Exception> {
    let resource_ref = match state.into_repr_owned() {
        ReprOwned::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let hash_state = downcast_hash_resource_ref(&resource_ref)?;
    let digest = hash_state.finalize_cloned()?;
    Ok(Term::binary(digest))
}

/// `crypto:hash_final_xof(State, Length) -> Digest`
///
/// Finalise a XOF (extendable-output function) streaming hash and return
/// `Length / 8` bytes of output. Only valid for XOF states (shake128, shake256);
/// raises `error:badarg` for fixed-length states.
///
/// Length is in BITS (same as `hash_xof/3`).
/// OTP source: `lib/crypto/src/crypto.erl:hash_final_xof/2`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_final_xof_nif`
///
/// Raises `error:badarg` if State is not a XOF hash resource, or Length is not
/// a non-negative integer.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_final_xof", arity = 2, cost = 10)]
pub fn bif_hash_final_xof_2(state: Term, length: Term) -> Result<Term, Exception> {
    let out_bits = match length.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let resource_ref = match state.into_repr_owned() {
        ReprOwned::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let hash_state = downcast_hash_resource_ref(&resource_ref)?;
    let digest = hash_state.finalize_xof_cloned(out_bits)?;
    Ok(Term::binary(digest))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a fresh fixed-length hash state term (`crypto:hash_init(sha256)`).
    fn fresh_state() -> Term {
        bif_hash_init_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"sha256").expect("static atom"),
        ))
        .expect("hash_init must succeed for sha256")
    }

    /// Build a fresh XOF hash state term (`crypto:hash_init(shake128)`).
    fn fresh_xof_state() -> Term {
        bif_hash_init_1_inner(Term::atom(
            erly_symbols::Atom::from_utf8(b"shake128").expect("static atom"),
        ))
        .expect("hash_init must succeed for shake128")
    }

    /// Force-close the resource behind a hash-state term, mirroring the
    /// resource subsystem's GC / explicit-close path. After this the inner
    /// `Option` is `None`, so a subsequent streaming call hits a stale handle.
    fn force_close(state: &Term) {
        match state.view() {
            ReprView::Resource(r) => r.close(),
            other => panic!("expected a resource term, got {other:?}"),
        }
    }

    fn is_badarg(exc: &Exception) -> bool {
        matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg")
    }

    /// A stale (force-closed) hash handle fed to `crypto:hash_update/2` must
    /// raise `error:badarg`, never panic into `error:rust_panic`.
    ///
    /// OTP: a NIF invoked with a released resource handle returns `badarg`
    /// (`enif_get_resource` fails the downcast / the term is no longer a live
    /// handle). DREAM must match -- a closed handle is bad-but-valid-shape
    /// user input, not a framework-invariant violation.
    #[test]
    fn hash_update_on_closed_handle_raises_badarg() {
        let state = fresh_state();
        force_close(&state);
        let data = Term::binary(b"payload".to_vec());
        let err = bif_hash_update_2_inner(state, data)
            .expect_err("hash_update on a closed handle must raise, not return Ok");
        assert!(
            is_badarg(&err),
            "stale hash handle must raise error:badarg, got {:?}",
            err.value
        );
    }

    /// A stale (force-closed) fixed-length handle fed to `crypto:hash_final/1`
    /// must raise `error:badarg`, never panic.
    #[test]
    fn hash_final_on_closed_handle_raises_badarg() {
        let state = fresh_state();
        force_close(&state);
        let err = bif_hash_final_1_inner(state)
            .expect_err("hash_final on a closed handle must raise, not return Ok");
        assert!(
            is_badarg(&err),
            "stale hash handle must raise error:badarg, got {:?}",
            err.value
        );
    }

    /// A stale (force-closed) XOF handle fed to `crypto:hash_final_xof/2` must
    /// raise `error:badarg`, never panic.
    #[test]
    fn hash_final_xof_on_closed_handle_raises_badarg() {
        let state = fresh_xof_state();
        force_close(&state);
        let err = bif_hash_final_xof_2_inner(state, Term::int(256))
            .expect_err("hash_final_xof on a closed handle must raise, not return Ok");
        assert!(
            is_badarg(&err),
            "stale XOF hash handle must raise error:badarg, got {:?}",
            err.value
        );
    }
}
