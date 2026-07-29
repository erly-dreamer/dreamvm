//! ML-DSA (FIPS 204): the post-quantum digital signature algorithm
//! (formerly CRYSTALS-Dilithium). The signature sibling of `mlkem.rs`.
//!
//! Backs the `crypto:*` signature surface for the `mldsa44` / `mldsa65` /
//! `mldsa87` parameter sets:
//!
//! ```erlang
//! crypto:generate_key(mldsa65, [])            -> {PublicKey, PrivKey}
//! crypto:sign(mldsa65, none, Msg, PrivKey)    -> Signature
//! crypto:verify(mldsa65, none, Msg, Sig, PublicKey) -> boolean()
//! ```
//!
//! ## OTP semantics (OTP 29.0.1)
//!
//! - `generate_key/2` (the `/3` form with `PrivKeyIn = undefined`) returns
//!   `{PublicKey, PrivKey}` where both are the *raw FIPS 204 byte encodings*
//!   (no DER/PKCS#8 wrapper): the public key `pk` and the full secret key `sk`.
//!   `Params` is the empty list `[]` (matched by the `generate_key(Type, [],
//!   PrivKey)` clause, dispatching to `evp_generate_key_nif`). Key generation is
//!   randomized; `PrivKeyIn` is ignored.
//! - `sign(Type, DigestType, Msg, PrivKey)` produces a FIPS 204 signature over
//!   the whole `Msg` with an empty context string. **The `DigestType` argument
//!   is ignored**: probed against OTP 29.0.1, `none` / `sha256` / `sha512` all
//!   produce a valid pure-ML-DSA signature of the same size that cross-verifies
//!   (OTP does *not* select HashML-DSA off the digest type here). We mirror that:
//!   the digest type is accepted and ignored, exactly like the `eddsa` path.
//!   Signing is hedged (randomized), so signatures cannot be pinned to golden
//!   bytes; the differential anchor is cross-*verification* (below).
//! - `verify(Type, DigestType, Msg, Sig, PublicKey)` returns `true`/`false`.
//!
//! ## Scheduling
//!
//! OTP 29.0.1 keeps ML-DSA key generation, signing, and verification on the
//! ordinary scheduler. `evp_generate_key_nif`, `pkey_sign_nif`, and
//! `pkey_verify_nif` are registered with flags `0`. OTP's Erlang wrapper has a
//! separate dirty-CPU `pkey_sign_heavy_nif`, but its `is_heavy/1` table selects
//! only the twelve SLH-DSA variants, never `mldsa44`, `mldsa65`, or `mldsa87`;
//! verification has no heavy entry at all.
//!
//! DREAM preserves that split. Message/key/signature decoding and the FIPS 204
//! primitive return directly, consume no blocking-pool admission, and provide
//! no trap-cancellation boundary. The operation's reduction descriptor records
//! a baseline charge but cannot preempt work already in progress. A future
//! change to OTP's entry flags or heavy-algorithm table is the trigger to
//! reconsider this choice; the cost of lattice arithmetic alone is not.
//!
//! ## Byte layout (verified against OTP 29.0.1)
//!
//! | Variant   | pk (pub) | sk (priv) | sig  |
//! |-----------|----------|-----------|------|
//! | `mldsa44` | 1312     | 2560      | 2420 |
//! | `mldsa65` | 1952     | 4032      | 3309 |
//! | `mldsa87` | 2592     | 4896      | 4627 |
//!
//! These are the exact FIPS 204 sizes. RustCrypto `ml-dsa`'s `encode()` /
//! `decode()` produce and consume precisely these encodings (the full `sk`, not
//! the 32-byte seed; OTP emits the expanded `sk` on the wire, as with ML-KEM),
//! so DREAM's keys round-trip with OTP byte-for-byte. Cross-verified in
//! `tests/mldsa_kat.rs`: OTP signs, DREAM verifies (two independent FIPS 204
//! implementations agreeing), and DREAM signs under OTP's key and re-verifies.
//!
//! ## Crate choice and maturity
//!
//! RustCrypto `ml-dsa` is a pure-Rust FIPS 204 implementation, the
//! signature sibling of the `ml-kem` crate already adopted for ML-KEM. It is a
//! stable (non-RC, non-pre-release) release on the stable `signature` 3.0 trait
//! crate: the same maturity bar as the shipped `ml-kem`. Like every
//! RustCrypto PQC crate it carries an "implementation has never been
//! independently audited" note; ML-DSA is security-critical, so a hand-rolled
//! Dilithium would be strictly worse than this vetted implementation (and worse
//! than an honest `notsup`). The other exotic-signature tail stays honest
//! `notsup` for the #95 C backend precisely because no crate clears this bar:
//! SLH-DSA (`slh-dsa` is RC-only), ed448 (`ed448-goldilocks` is pre-release),
//! and the brainpool curves (`bp256`/`bp384` are RC and on an incompatible
//! elliptic-curve stack, with no `bp512` crate at all).
//!
//! OTP source: `lib/crypto/c_src/evp.c` (the EVP_PKEY ML-DSA keygen / sign /
//! verify path).

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use std::panic::{AssertUnwindSafe, catch_unwind};

use ml_dsa::signature::{Keypair, Signer, Verifier};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, ExpandedSigningKey, ExpandedSigningKeyBytes, Generate,
    MlDsa44, MlDsa65, MlDsa87, MlDsaParams, Signature, SigningKey, VerifyingKey,
};

use crate::hash::{atom_badarg, atom_notsup};

fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

fn notsup() -> Exception {
    Exception::error(Term::atom(atom_notsup().clone()))
}

/// The ML-DSA parameter set requested by the `Type` atom.
#[derive(Clone, Copy)]
pub(crate) enum Variant {
    MlDsa44,
    MlDsa65,
    MlDsa87,
}

impl Variant {
    /// Map a `Type` atom string to a parameter set. Only the three ML-DSA atoms
    /// OTP advertises in `crypto:supports(public_keys)` are recognised.
    pub(crate) fn from_atom(name: &str) -> Option<Self> {
        match name {
            "mldsa44" => Some(Variant::MlDsa44),
            "mldsa65" => Some(Variant::MlDsa65),
            "mldsa87" => Some(Variant::MlDsa87),
            _ => None,
        }
    }
}

/// Pull raw bytes out of a binary `Term`, or `error:badarg` for any non-binary.
fn binary_bytes(t: &Term) -> Result<Vec<u8>, Exception> {
    match t.view() {
        ReprView::Binary(b) => Ok(b.to_vec()),
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// Generic per-parameter-set operations.
//
// Unlike ml-kem (three distinct concrete modules), ml-dsa exposes one generic
// `SigningKey<P: MlDsaParams>` / `VerifyingKey<P>` / `Signature<P>`, so a single
// generic function per operation stays readable -- three concrete arms would be
// pure duplication. The `Variant` -> concrete-`P` fan-out lives in the three
// public entry points at the bottom.
// ---------------------------------------------------------------------------

fn generate<P: MlDsaParams>() -> (Vec<u8>, Vec<u8>) {
    // Self-seeded from the OS RNG (getrandom feature), matching OTP's randomized
    // keygen. The no-argument `Generate::generate()` avoids threading a
    // workspace-version RNG through ml-dsa's own rand_core bound.
    let sk = SigningKey::<P>::generate();
    let vk = sk.verifying_key();
    // OTP emits the raw FIPS 204 encodings: the full expanded `sk` (not the
    // 32-byte seed) and the encoded public key. `to_expanded` is `#[deprecated]`
    // upstream in favour of seeds, but OTP/OpenSSL use the expanded form on the
    // wire, so DREAM must too for byte-interop -- the deliberate choice mirrors
    // ml-kem's expanded-dk handling.
    #[allow(deprecated)]
    let sk_bytes = sk.expanded_key().to_expanded().to_vec();
    (vk.encode().to_vec(), sk_bytes)
}

fn sign<P: MlDsaParams>(msg: &[u8], priv_bytes: &[u8]) -> Result<Vec<u8>, Exception> {
    // A wrong-length secret key is a bad argument (OTP: "Couldn't get key").
    let enc = ExpandedSigningKeyBytes::<P>::try_from(priv_bytes).map_err(|_| badarg())?;
    // `from_expanded` does not validate the expanded key and can *panic* on a
    // structurally-malformed (but correctly-sized) key. A panic would crash the
    // scheduler thread, which the resilience doctrine forbids for user-supplied
    // input, so we contain it and surface `badarg` instead. Signing itself is
    // deterministic (empty-context ML-DSA), so the whole path is pure.
    #[allow(deprecated)]
    let sig_bytes = catch_unwind(AssertUnwindSafe(|| {
        let sk = ExpandedSigningKey::<P>::from_expanded(&enc);
        sk.try_sign(msg)
            .map(|sig: Signature<P>| sig.encode().to_vec())
    }))
    .map_err(|_| badarg())?
    .map_err(|_| badarg())?;
    Ok(sig_bytes)
}

fn verify<P: MlDsaParams>(
    msg: &[u8],
    sig_bytes: &[u8],
    pub_bytes: &[u8],
) -> Result<bool, Exception> {
    // A wrong-length public key is a bad ARGUMENT (OTP: "Couldn't get key").
    let enc = EncodedVerifyingKey::<P>::try_from(pub_bytes).map_err(|_| badarg())?;
    let vk = VerifyingKey::<P>::decode(&enc);
    // A wrong-length / malformed signature is a non-verifying INPUT -- OTP
    // returns `false`, never a spurious `true`.
    let Ok(sig_arr) = EncodedSignature::<P>::try_from(sig_bytes) else {
        return Ok(false);
    };
    let Some(sig) = Signature::<P>::decode(&sig_arr) else {
        return Ok(false);
    };
    Ok(vk.verify(msg, &sig).is_ok())
}

// ---------------------------------------------------------------------------
// Public entry points -- called from the generate_key / sign / verify dispatch.
// ---------------------------------------------------------------------------

/// `crypto:generate_key(mldsaNN, [])` -> `{PublicKey, PrivKey}`.
pub(crate) fn dispatch_generate(name: &str) -> Result<Term, Exception> {
    let variant = Variant::from_atom(name).ok_or_else(notsup)?;
    let (pk, sk) = match variant {
        Variant::MlDsa44 => generate::<MlDsa44>(),
        Variant::MlDsa65 => generate::<MlDsa65>(),
        Variant::MlDsa87 => generate::<MlDsa87>(),
    };
    Ok(Term::tuple(vec![Term::binary(pk), Term::binary(sk)]))
}

/// `crypto:sign(mldsaNN, _DigestType, Msg, PrivKey)` -> `Signature`.
/// The digest type is ignored (OTP does likewise for ML-DSA).
pub(crate) fn dispatch_sign(name: &str, msg: &[u8], key: &Term) -> Result<Term, Exception> {
    let variant = Variant::from_atom(name).ok_or_else(notsup)?;
    let priv_bytes = binary_bytes(key)?;
    let sig = match variant {
        Variant::MlDsa44 => sign::<MlDsa44>(msg, &priv_bytes)?,
        Variant::MlDsa65 => sign::<MlDsa65>(msg, &priv_bytes)?,
        Variant::MlDsa87 => sign::<MlDsa87>(msg, &priv_bytes)?,
    };
    Ok(Term::binary(sig))
}

/// `crypto:verify(mldsaNN, _DigestType, Msg, Sig, PublicKey)` -> `boolean()`.
pub(crate) fn dispatch_verify(
    name: &str,
    msg: &[u8],
    sig: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let variant = Variant::from_atom(name).ok_or_else(notsup)?;
    let sig_bytes = binary_bytes(sig)?;
    let pub_bytes = binary_bytes(key)?;
    match variant {
        Variant::MlDsa44 => verify::<MlDsa44>(msg, &sig_bytes, &pub_bytes),
        Variant::MlDsa65 => verify::<MlDsa65>(msg, &sig_bytes, &pub_bytes),
        Variant::MlDsa87 => verify::<MlDsa87>(msg, &sig_bytes, &pub_bytes),
    }
}
