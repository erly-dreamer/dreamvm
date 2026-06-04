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
//! Same fixed-length set as `crypto:hash/2`. SHAKE128/256 (XOF) are not
//! supported; `hash_xof/3` is the XOF surface. Raises `error:notsup` for
//! unsupported or XOF algorithms; `error:badarg` for bad argument types.

use std::any::Any;
use std::sync::{Arc, Mutex};

use digest::Digest;
use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, Repr, ResourceRef, Term};
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

use crate::hash::{atom_badarg, atom_notsup};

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
/// the 14-variant fixed-length algorithm set for v0.4.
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
/// Copy-on-update: `clone_and_update` clones the inner `HashStateInner` and
/// returns a new `Arc<HashStateResource>`, leaving `self` unchanged.
pub(crate) struct HashStateResource {
    state: Mutex<Option<HashStateInner>>,
}

impl HashStateResource {
    fn new(inner: HashStateInner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(inner)),
        })
    }

    /// Clone the inner state, apply `data`, and return a new Arc.
    fn clone_and_update(&self, data: &[u8]) -> Arc<Self> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .as_ref()
            .expect("hash_update called on a closed hash state resource");
        let mut cloned = inner.clone();
        cloned.update(data);
        Self::new(cloned)
    }

    /// Clone the inner state and finalize, returning the digest bytes.
    fn finalize_cloned(&self) -> Vec<u8> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let inner = guard
            .as_ref()
            .expect("hash_final called on a closed hash state resource");
        inner.clone().finalize()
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
/// accumulator for `Algorithm`.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_init/1`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_init_nif`
///
/// Raises `error:notsup` for unknown or XOF algorithms.
/// Raises `error:badarg` if Algorithm is not an atom.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_init", arity = 1, cost = 10)]
pub fn bif_hash_init_1(algo: Term) -> Result<Term, Exception> {
    let inner = match &algo.0 {
        Repr::Atom(a) => match a.atom().as_str() {
            "sha" | "sha1" => HashStateInner::Sha1(RingSha1Ctx::new()),
            "sha224" => HashStateInner::Sha224(Sha224::new()),
            "sha256" => HashStateInner::Sha256(Sha256::new()),
            "sha384" => HashStateInner::Sha384(Sha384::new()),
            "sha512" => HashStateInner::Sha512(Sha512::new()),
            "sha512_224" => HashStateInner::Sha512_224(Sha512_224::new()),
            "sha512_256" => HashStateInner::Sha512_256(Sha512_256::new()),
            "sha3_224" => HashStateInner::Sha3_224(Sha3_224::new()),
            "sha3_256" => HashStateInner::Sha3_256(Sha3_256::new()),
            "sha3_384" => HashStateInner::Sha3_384(Sha3_384::new()),
            "sha3_512" => HashStateInner::Sha3_512(Sha3_512::new()),
            "ripemd160" => HashStateInner::Ripemd160(Ripemd160::new()),
            "sm3" => HashStateInner::Sm3(Sm3::new()),
            "md5" => HashStateInner::Md5(Md5::new()),
            "shake128" | "shake256" => {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            }
            _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
        },
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let arc = HashStateResource::new(inner);
    Ok(Term::resource(arc.into_resource_ref()))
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

    let resource_ref = match &state.0 {
        Repr::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let hash_state = downcast_hash_resource_ref(resource_ref)?;
    let new_arc = hash_state.clone_and_update(&data_bytes);
    Ok(Term::resource(new_arc.into_resource_ref()))
}

/// `crypto:hash_final(State) -> Digest`
///
/// Finalise the hash computation and return the digest binary.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_final/1`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_final_nif`
///
/// Raises `error:badarg` if State is not a hash resource.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_final", arity = 1, cost = 10)]
pub fn bif_hash_final_1(state: Term) -> Result<Term, Exception> {
    let resource_ref = match state.into_repr() {
        Repr::Resource(r) => r,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let hash_state = downcast_hash_resource_ref(&resource_ref)?;
    let digest = hash_state.finalize_cloned();
    Ok(Term(Repr::Binary(digest)))
}
