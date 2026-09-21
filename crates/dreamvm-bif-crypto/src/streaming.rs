//! `crypto:hash_init/1`, `crypto:hash_update/2`, and `crypto:hash_final/1`:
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
use dreamvm_term::{ErasedResource, ResourceRef};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprOwned, ReprView, Term};
use md4::Md4;
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

    fn finalize_xof(self, out_bits: usize) -> Result<Vec<u8>, HashStateFailure> {
        match self {
            Self::Xof(hash) => hash.finalize_xof(out_bits >> 3),
            Self::Fixed(hash) => {
                let digest = hash.finalize();
                if digest.len() == out_bits >> 3 {
                    Ok(digest)
                } else {
                    Err(HashStateFailure::LowLevel)
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HashStateFailure {
    Badarg,
    Allocation,
    LowLevel,
}

/// Exact native error families emitted by OTP's streaming-hash NIF leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) enum StreamingNifError {
    InitBadDigestType,
    UpdateBadState,
    FinalBadState,
    XofBadState,
    XofBadLength,
    XofLowLevel,
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl StreamingNifError {
    const fn function(self) -> &'static str {
        match self {
            Self::InitBadDigestType => "hash_init_nif",
            Self::UpdateBadState => "hash_update_nif",
            Self::FinalBadState => "hash_final_nif",
            Self::XofBadState | Self::XofBadLength | Self::XofLowLevel => "hash_final_xof_nif",
        }
    }

    #[cfg(test)]
    const fn arity(self) -> usize {
        match self {
            Self::InitBadDigestType | Self::FinalBadState => 1,
            Self::UpdateBadState | Self::XofBadState | Self::XofBadLength | Self::XofLowLevel => 2,
        }
    }

    pub(crate) const fn class(self) -> &'static str {
        match self {
            Self::XofLowLevel => "error",
            Self::InitBadDigestType
            | Self::UpdateBadState
            | Self::FinalBadState
            | Self::XofBadState
            | Self::XofBadLength => "badarg",
        }
    }

    pub(crate) const fn line(self) -> i64 {
        match self {
            Self::InitBadDigestType => 175,
            Self::UpdateBadState => 219,
            Self::FinalBadState => 253,
            Self::XofBadState => 571,
            Self::XofBadLength => 573,
            Self::XofLowLevel => 583,
        }
    }

    pub(crate) const fn argument(self) -> Option<i64> {
        match self {
            Self::InitBadDigestType | Self::UpdateBadState | Self::FinalBadState => Some(0),
            Self::XofBadState => Some(0),
            Self::XofBadLength => Some(1),
            Self::XofLowLevel => Some(-1),
        }
    }

    pub(crate) const fn message(self) -> &'static str {
        match self {
            Self::InitBadDigestType => "Bad digest type",
            Self::UpdateBadState | Self::FinalBadState | Self::XofBadState => "Bad state",
            Self::XofBadLength => "Bad len",
            Self::XofLowLevel => "Low-level call EVP_DigestFinalXOF failed",
        }
    }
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
    pub(crate) fn new(inner: HashOrXofInner) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(Some(inner)),
        })
    }

    /// Clone the inner state, apply `data`, and return a new Arc.
    ///
    /// A stale handle (the resource was force-closed by the resource
    /// subsystem's GC / explicit-close path, so the inner `Option` is `None`)
    /// raises `error:badarg`, never a VM crash -- matching the sibling
    /// `CipherStateResource::update` and OTP's behaviour when a NIF is invoked
    /// with a released resource handle.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn clone_and_update(&self, data: &[u8]) -> Result<Arc<Self>, HashStateFailure> {
        let mut cloned = self.clone_inner()?;
        cloned.update(data);
        Ok(Self::new(cloned))
    }

    pub(crate) fn clone_inner(&self) -> Result<HashOrXofInner, HashStateFailure> {
        let guard = self.state.lock().unwrap_or_else(|p| p.into_inner());
        guard.as_ref().cloned().ok_or(HashStateFailure::Badarg)
    }

    /// Clone the state and finalize it using OTP's ordinary output size.
    /// SHAKE128 defaults to 16 bytes and SHAKE256 to 32 bytes.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn finalize_cloned(&self) -> Result<Vec<u8>, HashStateFailure> {
        self.clone_inner()?.finalize_default()
    }

    /// Clone the inner state and finalize with `out_bits` bits of output.
    /// Fixed-length states accept their exact digest width. A stale handle is
    /// rejected without crashing the VM.
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    fn finalize_xof_cloned(&self, out_bits: usize) -> Result<Vec<u8>, HashStateFailure> {
        self.clone_inner()?.finalize_xof(out_bits)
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

// ---------------------------------------------------------------------------
// Typed downcast
// ---------------------------------------------------------------------------

/// Downcast a `ResourceRef` to `&HashStateResource` via `ErasedResource::as_any`.
///
/// Returns `Err(badarg)` if the type_name does not match or the `Any` downcast
/// fails (both indicate the caller passed a non-hash-state resource term).
///
/// OTP analog: `enif_get_resource` in `erl_nif.c`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn downcast_hash_resource_ref<'resource>(
    resource_ref: &'resource ResourceRef,
    error: StreamingNifError,
    arguments: &[Term],
) -> Result<&'resource HashStateResource, Exception> {
    let expected = std::any::type_name::<HashStateResource>();
    if resource_ref.type_name() != expected {
        return Err(legacy_nif_error(error, arguments));
    }
    let any_ref: &dyn Any = resource_ref.as_erased_any();
    any_ref
        .downcast_ref::<HashStateResource>()
        .ok_or_else(|| legacy_nif_error(error, arguments))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn legacy_state_failure(failure: HashStateFailure, arguments: &[Term]) -> Exception {
    match failure {
        HashStateFailure::Badarg => Exception::error(Term::atom(atom_badarg().clone())),
        HashStateFailure::Allocation => {
            Exception::error(Term::atom(erly_symbols::Atom::known("system_limit")))
        }
        HashStateFailure::LowLevel => legacy_nif_error(StreamingNifError::XofLowLevel, arguments),
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn legacy_nif_reason(error: StreamingNifError) -> Term {
    let charlist = |value: &str| {
        value.bytes().rev().fold(Term::nil(), |tail, byte| {
            Term::cons(Term::int(i64::from(byte)), tail)
        })
    };
    let details = Term::map_from_pairs(vec![
        (
            Term::atom(erly_symbols::Atom::known("c_function_arg_num")),
            Term::int(
                error
                    .argument()
                    .expect("streaming NIF errors carry an argument role"),
            ),
        ),
        (
            Term::atom(erly_symbols::Atom::known("c_file_name")),
            charlist("hash.c"),
        ),
        (
            Term::atom(erly_symbols::Atom::known("c_file_line_num")),
            Term::int(error.line()),
        ),
    ]);
    Term::tuple(vec![
        Term::atom(erly_symbols::Atom::known(error.class())),
        details,
        charlist(error.message()),
    ])
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn legacy_nif_error(error: StreamingNifError, arguments: &[Term]) -> Exception {
    let args = arguments.iter().rev().fold(Term::nil(), |tail, argument| {
        Term::cons(argument.clone(), tail)
    });
    Exception::error(legacy_nif_reason(error))
        .with_synthetic_top_frame(
            Term::atom(erly_symbols::Atom::known("crypto")),
            Term::atom(erly_symbols::Atom::known(error.function())),
            args,
        )
        .with_omitted_raise_site_frame()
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
/// # Errors
///
/// Raises `error:badarg` for unknown algorithms (OTP 29.0.5 parity).
/// Raises `error:badarg` if Algorithm is not an atom.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_init_nif",
    arity = 1,
    cost = 5,
    visibility = "private_nif"
)]
pub fn bif_hash_init_1(algo: Term) -> Result<Term, Exception> {
    let arguments = [algo.clone()];
    match algo.view() {
        ReprView::Atom(a) => new_hash_state(a.atom().as_str())
            .map(HashStateResource::new)
            .map(HashStateResource::into_resource_ref)
            .map(Term::resource)
            .ok_or_else(|| legacy_nif_error(StreamingNifError::InitBadDigestType, &arguments)),
        _ => Err(legacy_nif_error(
            StreamingNifError::InitBadDigestType,
            &arguments,
        )),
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
/// # Errors
///
/// Raises `error:badarg` if State is not a hash resource or Data is not binary.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_update_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_hash_update_2(state: Term, data: Term) -> Result<Term, Exception> {
    let arguments = [state.clone(), data.clone()];
    let resource_ref = match state.view() {
        ReprView::Resource(r) => r,
        _ => {
            return Err(legacy_nif_error(
                StreamingNifError::UpdateBadState,
                &arguments,
            ));
        }
    };

    let hash_state =
        downcast_hash_resource_ref(resource_ref, StreamingNifError::UpdateBadState, &arguments)?;
    let data_bytes = match data.view() {
        ReprView::Binary(bytes) => bytes,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let new_arc = hash_state
        .clone_and_update(data_bytes)
        .map_err(|failure| match failure {
            HashStateFailure::Badarg => {
                legacy_nif_error(StreamingNifError::UpdateBadState, &arguments)
            }
            other => legacy_state_failure(other, &arguments),
        })?;
    Ok(Term::resource(new_arc.into_resource_ref()))
}

/// `crypto:hash_final(State) -> Digest`
///
/// Finalise the hash computation and return the digest binary. SHAKE128 and
/// SHAKE256 use OTP's 16-byte and 32-byte default output sizes.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_final/1`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_final_nif`
///
/// # Errors
///
/// Raises `error:badarg` if State is not a hash resource.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_final_nif",
    arity = 1,
    cost = 8,
    visibility = "private_nif"
)]
pub fn bif_hash_final_1(state: Term) -> Result<Term, Exception> {
    let arguments = [state.clone()];
    let resource_ref = match state.into_repr_owned() {
        ReprOwned::Resource(r) => r,
        _ => {
            return Err(legacy_nif_error(
                StreamingNifError::FinalBadState,
                &arguments,
            ));
        }
    };

    let hash_state =
        downcast_hash_resource_ref(&resource_ref, StreamingNifError::FinalBadState, &arguments)?;
    let digest = hash_state
        .finalize_cloned()
        .map_err(|failure| match failure {
            HashStateFailure::Badarg => {
                legacy_nif_error(StreamingNifError::FinalBadState, &arguments)
            }
            other => legacy_state_failure(other, &arguments),
        })?;
    Ok(Term::binary(digest))
}

/// `crypto:hash_final_xof(State, Length) -> Digest`
///
/// Finalise a streaming hash and return `Length / 8` bytes of output. SHAKE
/// accepts arbitrary nonnegative lengths. A fixed digest accepts its exact
/// ordinary width and reports the provider failure for other widths.
///
/// Length is in BITS (same as `hash_xof/3`).
/// OTP source: `lib/crypto/src/crypto.erl:hash_final_xof/2`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_final_xof_nif`
///
/// # Errors
///
/// Raises `error:badarg` if State is not a hash resource, or Length is not a
/// non-negative integer. State validation precedes length validation, matching
/// OTP's native wrapper.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "hash_final_xof_nif",
    arity = 2,
    cost = 10,
    visibility = "private_nif"
)]
pub fn bif_hash_final_xof_2(state: Term, length: Term) -> Result<Term, Exception> {
    let arguments = [state.clone(), length.clone()];
    let resource_ref = match state.into_repr_owned() {
        ReprOwned::Resource(r) => r,
        _ => {
            return Err(legacy_nif_error(StreamingNifError::XofBadState, &arguments));
        }
    };

    let hash_state =
        downcast_hash_resource_ref(&resource_ref, StreamingNifError::XofBadState, &arguments)?;
    let out_bits = match length.view() {
        ReprView::Int(n) => match u32::try_from(n) {
            Ok(bits) => bits as usize,
            Err(_) => {
                return Err(legacy_nif_error(
                    StreamingNifError::XofBadLength,
                    &arguments,
                ));
            }
        },
        _ => {
            return Err(legacy_nif_error(
                StreamingNifError::XofBadLength,
                &arguments,
            ));
        }
    };
    let digest = hash_state
        .finalize_xof_cloned(out_bits)
        .map_err(|failure| match failure {
            HashStateFailure::Badarg => {
                legacy_nif_error(StreamingNifError::XofBadState, &arguments)
            }
            other => legacy_state_failure(other, &arguments),
        })?;
    Ok(Term::binary(digest))
}

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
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

    fn assert_nif_error(exc: &Exception, expected: StreamingNifError) {
        assert_eq!(exc.value, legacy_nif_reason(expected));
        assert!(exc.omit_raise_site_frame);
        let (module, function, args) = exc
            .synthetic_top_frame
            .as_deref()
            .expect("private NIF failure carries one synthetic args frame");
        assert!(matches!(module.view(), ReprView::Atom(atom) if atom.atom().as_str() == "crypto"));
        assert!(
            matches!(function.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected.function())
        );
        let mut count = 0;
        let mut cursor = args;
        loop {
            match cursor.view() {
                ReprView::Nil => break,
                ReprView::Cons(_, tail) => {
                    count += 1;
                    cursor = tail;
                }
                other => panic!("private NIF frame args must be a proper list, got {other:?}"),
            }
        }
        assert_eq!(count, expected.arity());
    }

    /// A stale (force-closed) hash handle fed to `crypto:hash_update/2` must
    /// raise OTP's structured `Bad state` reason, never panic.
    ///
    /// OTP: a NIF invoked with a released resource handle returns `badarg`
    /// (`enif_get_resource` fails the downcast / the term is no longer a live
    /// handle). DREAM must preserve the NIF's exact user-input failure rather
    /// than treating a closed handle as a framework invariant violation.
    #[test]
    fn hash_update_on_closed_handle_raises_structured_bad_state() {
        let state = fresh_state();
        force_close(&state);
        let data = Term::binary(b"payload".to_vec());
        let err = bif_hash_update_2_inner(state, data)
            .expect_err("hash_update on a closed handle must raise, not return Ok");
        assert_nif_error(&err, StreamingNifError::UpdateBadState);
    }

    /// A stale (force-closed) fixed-length handle fed to `crypto:hash_final/1`
    /// must raise OTP's structured `Bad state` reason, never panic.
    #[test]
    fn hash_final_on_closed_handle_raises_structured_bad_state() {
        let state = fresh_state();
        force_close(&state);
        let err = bif_hash_final_1_inner(state)
            .expect_err("hash_final on a closed handle must raise, not return Ok");
        assert_nif_error(&err, StreamingNifError::FinalBadState);
    }

    /// A stale (force-closed) XOF handle fed to `crypto:hash_final_xof/2` must
    /// raise OTP's structured `Bad state` reason, never panic.
    #[test]
    fn hash_final_xof_on_closed_handle_raises_structured_bad_state() {
        let state = fresh_xof_state();
        force_close(&state);
        let err = bif_hash_final_xof_2_inner(state, Term::int(256))
            .expect_err("hash_final_xof on a closed handle must raise, not return Ok");
        assert_nif_error(&err, StreamingNifError::XofBadState);
    }
}
