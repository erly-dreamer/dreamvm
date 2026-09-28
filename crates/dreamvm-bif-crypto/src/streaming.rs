//! Selected streaming-hash state behind OTP `crypto.beam` private NIF stubs.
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
//! ## BEAM semantics for state terms
//!
//! The `State` returned by `hash_init` and `hash_update` is an opaque BEAM
//! term wrapping a `ResourceRef`. Resources compare by identity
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
//! `ErasedResource::as_any` which returns `&dyn Any`,
//! enabling `Any::downcast_ref::<HashStateResource>()`.
//!
//! The OTP analog is `enif_get_resource`, the typed downcast from
//! an opaque NIF resource term to the concrete resource type.
//!
//! ## Supported algorithms
//!
//! Fixed-length set as `crypto:hash/2` plus SHAKE128/SHAKE256 (XOF).
//! XOF states may be finalized with `hash_final/1`, which uses OTP's default
//! 16-byte SHAKE128 or 32-byte SHAKE256 output, or with
//! `hash_final_xof/2` for a caller-selected length.
//! Fixed-length states accept their exact digest width through
//! `hash_final_xof/2`; other widths raise OTP's low-level NIF error.
//!
//! OTP source: `lib/crypto/src/crypto.erl:hash_final_xof/2`,
//!             `lib/crypto/c_src/hash.c:hash_final_xof_nif`.
//! Length in `hash_final_xof/2` is in BITS (same as `hash_xof/3`).
//! OTP verified: `len>>3` bytes produced per `EVP_DigestFinalXOF`.

use std::any::Any;
use std::sync::{Arc, Mutex};

use blake2::{Blake2b512, Blake2s256};
use digest::Digest;
use dreamvm_term::{ErasedResource, ResourceRef};
use md4::Md4;
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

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
/// the full fixed-length algorithm set. Every variant must also be reachable
/// from `crypto:hash_init/1` and advertised by `crypto:supports(hashs)`: a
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

    pub(crate) fn finalize(self) -> Vec<u8> {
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
/// XOF states are finalized via `hash_final/1` at their OTP default size or
/// via `hash_final_xof/2` at a caller-selected size.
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

    /// Finalize and produce exactly `out_len` bytes without an infallible
    /// intermediate boxed allocation.
    fn finalize_xof(self, out_len: usize) -> Result<Vec<u8>, HashStateFailure> {
        use sha3::digest::{ExtendableOutput, XofReader};

        let mut output = Vec::new();
        output
            .try_reserve_exact(out_len)
            .map_err(|_| HashStateFailure::Allocation)?;
        output.resize(out_len, 0);
        match self {
            Self::Shake128(h) => h.finalize_xof().read(&mut output),
            Self::Shake256(h) => h.finalize_xof().read(&mut output),
        }
        Ok(output)
    }

    #[cfg(feature = "term-heap-kernel-migration")]
    pub(crate) fn into_reader(self) -> XofReaderInner {
        use sha3::digest::ExtendableOutput;

        match self {
            Self::Shake128(hash) => XofReaderInner::Shake128(hash.finalize_xof()),
            Self::Shake256(hash) => XofReaderInner::Shake256(hash.finalize_xof()),
        }
    }
}

/// Host-owned SHAKE reader retained by the selected bounded XOF continuation.
#[cfg(feature = "term-heap-kernel-migration")]
pub(crate) enum XofReaderInner {
    Shake128(sha3::Shake128Reader),
    Shake256(sha3::Shake256Reader),
}

#[cfg(feature = "term-heap-kernel-migration")]
impl XofReaderInner {
    pub(crate) fn read(&mut self, destination: &mut [u8]) {
        use sha3::digest::XofReader;

        match self {
            Self::Shake128(reader) => reader.read(destination),
            Self::Shake256(reader) => reader.read(destination),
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
    pub(crate) fn update(&mut self, data: &[u8]) {
        match self {
            Self::Fixed(h) => h.update(data),
            Self::Xof(x) => x.update(data),
        }
    }

    pub(crate) fn finalize_default(self) -> Result<Vec<u8>, HashStateFailure> {
        match self {
            Self::Fixed(hash) => Ok(hash.finalize()),
            Self::Xof(XofStateInner::Shake128(hash)) => {
                XofStateInner::Shake128(hash).finalize_xof(16)
            }
            Self::Xof(XofStateInner::Shake256(hash)) => {
                XofStateInner::Shake256(hash).finalize_xof(32)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HashStateFailure {
    Badarg,
    Allocation,
}

pub(crate) fn new_hash_state(name: &str) -> Option<HashOrXofInner> {
    let state = match name {
        "sha" => HashOrXofInner::Fixed(HashStateInner::Sha1(RingSha1Ctx::new())),
        "sha224" => HashOrXofInner::Fixed(HashStateInner::Sha224(Sha224::new())),
        "sha256" => HashOrXofInner::Fixed(HashStateInner::Sha256(Sha256::new())),
        "sha384" => HashOrXofInner::Fixed(HashStateInner::Sha384(Sha384::new())),
        "sha512" => HashOrXofInner::Fixed(HashStateInner::Sha512(Sha512::new())),
        "sha512_224" => HashOrXofInner::Fixed(HashStateInner::Sha512_224(Sha512_224::new())),
        "sha512_256" => HashOrXofInner::Fixed(HashStateInner::Sha512_256(Sha512_256::new())),
        "sha3_224" => HashOrXofInner::Fixed(HashStateInner::Sha3_224(Sha3_224::new())),
        "sha3_256" => HashOrXofInner::Fixed(HashStateInner::Sha3_256(Sha3_256::new())),
        "sha3_384" => HashOrXofInner::Fixed(HashStateInner::Sha3_384(Sha3_384::new())),
        "sha3_512" => HashOrXofInner::Fixed(HashStateInner::Sha3_512(Sha3_512::new())),
        "ripemd160" => HashOrXofInner::Fixed(HashStateInner::Ripemd160(Ripemd160::new())),
        "sm3" => HashOrXofInner::Fixed(HashStateInner::Sm3(Sm3::new())),
        "md5" => HashOrXofInner::Fixed(HashStateInner::Md5(Md5::new())),
        "md4" => HashOrXofInner::Fixed(HashStateInner::Md4(Md4::new())),
        "blake2b" => HashOrXofInner::Fixed(HashStateInner::Blake2b512(Blake2b512::new())),
        "blake2s" => HashOrXofInner::Fixed(HashStateInner::Blake2s256(Blake2s256::new())),
        "shake128" => HashOrXofInner::Xof(XofStateInner::Shake128(Shake128::default())),
        "shake256" => HashOrXofInner::Xof(XofStateInner::Shake256(Shake256::default())),
        // OTP's canonical SHA-1 atom is `sha`; `sha1` is not an alias.
        "sha1" => return None,
        _ => return None,
    };
    Some(state)
}

// ---------------------------------------------------------------------------
// HashStateResource -- implements ErasedResource directly
// ---------------------------------------------------------------------------

/// The streaming hash state stored as a `Repr::Resource` term.
///
/// Implements `ErasedResource` directly so the selected private NIFs can
/// downcast the resource through the holder's typed projection.
///
/// Holds either a fixed-length `HashStateInner` or a XOF `XofStateInner`
/// so a single resource type covers both `hash_final/1` and `hash_final_xof/2`.
///
/// Copy-on-update: selected `hash_update_nif/2` clones the inner state into a
/// new resource, leaving `self` unchanged.
pub(crate) struct HashStateResource {
    state: Mutex<Option<HashOrXofInner>>,
}

impl HashStateResource {
    pub(crate) fn new(inner: HashOrXofInner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(inner)),
        })
    }

    pub(crate) fn clone_inner(&self) -> Result<HashOrXofInner, HashStateFailure> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.as_ref().cloned().ok_or(HashStateFailure::Badarg)
    }

    /// Produce a `ResourceRef` from this `Arc<HashStateResource>`.
    pub(crate) fn into_resource_ref(self: Arc<Self>) -> ResourceRef {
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
