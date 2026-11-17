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
#[derive(Clone)]
pub(crate) enum HashStateInner {
    Sha1(sha1::Sha1),
    Sha224(Sha224),
    Sha256(Sha256),
    Sha384(Box<Sha384>),
    Sha512(Box<Sha512>),
    Sha512_224(Box<Sha512_224>),
    Sha512_256(Box<Sha512_256>),
    Sha3_224(Box<Sha3_224>),
    Sha3_256(Box<Sha3_256>),
    Sha3_384(Box<Sha3_384>),
    Sha3_512(Box<Sha3_512>),
    Ripemd160(Ripemd160),
    Sm3(Sm3),
    Md5(Md5),
    Md4(Md4),
    Blake2b512(Box<Blake2b512>),
    Blake2s256(Blake2s256),
}

impl HashStateInner {
    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Sha1(h) => Digest::update(h, data),
            Self::Sha224(h) => Digest::update(h, data),
            Self::Sha256(h) => Digest::update(h, data),
            Self::Sha384(h) => Digest::update(h.as_mut(), data),
            Self::Sha512(h) => Digest::update(h.as_mut(), data),
            Self::Sha512_224(h) => Digest::update(h.as_mut(), data),
            Self::Sha512_256(h) => Digest::update(h.as_mut(), data),
            Self::Sha3_224(h) => Digest::update(h.as_mut(), data),
            Self::Sha3_256(h) => Digest::update(h.as_mut(), data),
            Self::Sha3_384(h) => Digest::update(h.as_mut(), data),
            Self::Sha3_512(h) => Digest::update(h.as_mut(), data),
            Self::Ripemd160(h) => Digest::update(h, data),
            Self::Sm3(h) => Digest::update(h, data),
            Self::Md5(h) => Digest::update(h, data),
            Self::Md4(h) => Digest::update(h, data),
            Self::Blake2b512(h) => Digest::update(h.as_mut(), data),
            Self::Blake2s256(h) => Digest::update(h, data),
        }
    }

    pub(crate) fn finalize(self) -> StackDigest {
        match self {
            Self::Sha1(h) => Digest::finalize(h).into(),
            Self::Sha224(h) => Digest::finalize(h).into(),
            Self::Sha256(h) => Digest::finalize(h).into(),
            Self::Sha384(h) => Digest::finalize(*h).into(),
            Self::Sha512(h) => Digest::finalize(*h).into(),
            Self::Sha512_224(h) => Digest::finalize(*h).into(),
            Self::Sha512_256(h) => Digest::finalize(*h).into(),
            Self::Sha3_224(h) => Digest::finalize(*h).into(),
            Self::Sha3_256(h) => Digest::finalize(*h).into(),
            Self::Sha3_384(h) => Digest::finalize(*h).into(),
            Self::Sha3_512(h) => Digest::finalize(*h).into(),
            Self::Ripemd160(h) => Digest::finalize(h).into(),
            Self::Sm3(h) => Digest::finalize(h).into(),
            Self::Md5(h) => Digest::finalize(h).into(),
            Self::Md4(h) => Digest::finalize(h).into(),
            Self::Blake2b512(h) => Digest::finalize(*h).into(),
            Self::Blake2s256(h) => Digest::finalize(h).into(),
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

    pub(crate) fn into_reader(self) -> XofReaderInner {
        use sha3::digest::ExtendableOutput;

        match self {
            Self::Shake128(hash) => XofReaderInner::Shake128(hash.finalize_xof()),
            Self::Shake256(hash) => XofReaderInner::Shake256(hash.finalize_xof()),
        }
    }
}

/// Host-owned SHAKE reader retained by the selected bounded XOF continuation.
pub(crate) enum XofReaderInner {
    Shake128(sha3::Shake128Reader),
    Shake256(sha3::Shake256Reader),
}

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
#[derive(Clone)]
pub(crate) enum HashOrXofInner {
    Fixed(HashStateInner),
    Xof(Box<XofStateInner>),
}

const _: () = assert!(core::mem::size_of::<HashOrXofInner>() <= 160);

impl HashOrXofInner {
    pub(crate) fn update(&mut self, data: &[u8]) {
        match self {
            Self::Fixed(h) => h.update(data),
            Self::Xof(x) => x.update(data),
        }
    }

    pub(crate) fn finalize_default(self) -> StackDigest {
        match self {
            Self::Fixed(hash) => hash.finalize(),
            Self::Xof(hash) => {
                let len = match hash.as_ref() {
                    XofStateInner::Shake128(_) => 16,
                    XofStateInner::Shake256(_) => 32,
                };
                let mut output = StackDigest {
                    bytes: [0; 64],
                    len,
                };
                hash.into_reader().read(&mut output.bytes[..len]);
                output
            }
        }
    }
}

/// Fixed-width digest bytes stay on the stack until destination installation.
pub(crate) struct StackDigest {
    bytes: [u8; 64],
    len: usize,
}

impl StackDigest {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

impl<N: digest::generic_array::ArrayLength<u8>> From<digest::generic_array::GenericArray<u8, N>>
    for StackDigest
{
    fn from(digest: digest::generic_array::GenericArray<u8, N>) -> Self {
        let mut output = Self {
            bytes: [0; 64],
            len: digest.len(),
        };
        output.bytes[..output.len].copy_from_slice(&digest);
        output
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HashStateFailure {
    Badarg,
}

pub(crate) fn new_hash_state(name: &str) -> Option<HashOrXofInner> {
    let state = match name {
        "sha" => HashOrXofInner::Fixed(HashStateInner::Sha1(sha1::Sha1::new())),
        "sha224" => HashOrXofInner::Fixed(HashStateInner::Sha224(Sha224::new())),
        "sha256" => HashOrXofInner::Fixed(HashStateInner::Sha256(Sha256::new())),
        "sha384" => HashOrXofInner::Fixed(HashStateInner::Sha384(Box::new(Sha384::new()))),
        "sha512" => HashOrXofInner::Fixed(HashStateInner::Sha512(Box::new(Sha512::new()))),
        "sha512_224" => {
            HashOrXofInner::Fixed(HashStateInner::Sha512_224(Box::new(Sha512_224::new())))
        }
        "sha512_256" => {
            HashOrXofInner::Fixed(HashStateInner::Sha512_256(Box::new(Sha512_256::new())))
        }
        "sha3_224" => HashOrXofInner::Fixed(HashStateInner::Sha3_224(Box::new(Sha3_224::new()))),
        "sha3_256" => HashOrXofInner::Fixed(HashStateInner::Sha3_256(Box::new(Sha3_256::new()))),
        "sha3_384" => HashOrXofInner::Fixed(HashStateInner::Sha3_384(Box::new(Sha3_384::new()))),
        "sha3_512" => HashOrXofInner::Fixed(HashStateInner::Sha3_512(Box::new(Sha3_512::new()))),
        "ripemd160" => HashOrXofInner::Fixed(HashStateInner::Ripemd160(Ripemd160::new())),
        "sm3" => HashOrXofInner::Fixed(HashStateInner::Sm3(Sm3::new())),
        "md5" => HashOrXofInner::Fixed(HashStateInner::Md5(Md5::new())),
        "md4" => HashOrXofInner::Fixed(HashStateInner::Md4(Md4::new())),
        "blake2b" => HashOrXofInner::Fixed(HashStateInner::Blake2b512(Box::new(Blake2b512::new()))),
        "blake2s" => HashOrXofInner::Fixed(HashStateInner::Blake2s256(Blake2s256::new())),
        "shake128" => HashOrXofInner::Xof(Box::new(XofStateInner::Shake128(Shake128::default()))),
        "shake256" => HashOrXofInner::Xof(Box::new(XofStateInner::Shake256(Shake256::default()))),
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn copied_accumulators_match_every_pinned_otp_default_digest() {
        use dreamvm_test_toolchain::OtpInstallation;
        use std::process::Command;

        let names = [
            "sha",
            "sha224",
            "sha256",
            "sha384",
            "sha512",
            "sha512_224",
            "sha512_256",
            "sha3_224",
            "sha3_256",
            "sha3_384",
            "sha3_512",
            "ripemd160",
            "sm3",
            "md5",
            "md4",
            "blake2b",
            "blake2s",
            "shake128",
            "shake256",
        ];
        let otp = OtpInstallation::discover().expect("pinned OTP installation");
        otp.require_pinned_version().unwrap();
        let eval = format!(
            "lists:foreach(fun(A) -> lists:foreach(fun(D) -> \
             io:format(\"~s~n\", [binary:encode_hex(crypto:hash(A,D))]) end, \
             [<<\"prefix\">>, <<\"prefixleft\">>, <<\"prefixright\">>]) end, [{}]), halt().",
            names.join(",")
        );
        let output = Command::new("timeout")
            .args(["--signal=TERM", "--kill-after=5s", "25s"])
            .arg(otp.executable("erl").unwrap())
            .args([
                "+S",
                "1",
                "-noshell",
                "-boot",
                "no_dot_erlang",
                "-eval",
                &eval,
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout).unwrap();
        let mut expected = output.lines();
        for name in names {
            let mut base = new_hash_state(name).unwrap();
            base.update(b"prefix");
            let mut left = base.clone();
            left.update(b"left");
            let mut right = base.clone();
            right.update(b"right");
            for state in [base, left, right] {
                let actual: String = state
                    .finalize_default()
                    .as_bytes()
                    .iter()
                    .map(|byte| format!("{byte:02X}"))
                    .collect();
                assert_eq!(Some(actual.as_str()), expected.next(), "{name}");
            }
        }
        assert!(expected.next().is_none());
    }
}
