//! ML-DSA backend for OTP's shared private pkey sign and verify NIFs.
//!
//! Public crypto:sign and crypto:verify remain BEAM wrappers. Their ordinary
//! NIFs share an MFA with RSA, DSS, ECDSA, and EdDSA, so this module supplies
//! only the algorithm operation selected by the shared lexical provider.

use std::panic::{AssertUnwindSafe, catch_unwind};

use ml_dsa::signature::{Keypair, Signer, Verifier};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, ExpandedSigningKey, ExpandedSigningKeyBytes, MlDsa44,
    MlDsa65, MlDsa87, MlDsaParams, Signature, SigningKey, VerifyingKey,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Variant {
    MlDsa44,
    MlDsa65,
    MlDsa87,
}

impl Variant {
    pub(crate) fn from_atom(name: &str) -> Option<Self> {
        match name {
            "mldsa44" => Some(Self::MlDsa44),
            "mldsa65" => Some(Self::MlDsa65),
            "mldsa87" => Some(Self::MlDsa87),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PrivateEncoding {
    Seed,
    Expanded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MldsaFailure {
    InvalidKey,
    Sign,
}

/// `(public key, expanded private key)` as OTP's `crypto:generate_key/2,3` returns them.
pub(crate) type KeyPair = (Vec<u8>, Vec<u8>);

pub(crate) const SEED_LEN: usize = 32;

/// Message signed and verified to prove an imported expanded key is consistent.
const IMPORT_PROBE: &[u8] = b"dreamvm ml-dsa key import";

fn key_pair_from_seed_for<P: MlDsaParams>(seed: &[u8; SEED_LEN]) -> KeyPair {
    let key = SigningKey::<P>::from_seed(&ml_dsa::Seed::from(*seed));
    #[expect(
        deprecated,
        reason = "OTP crypto:generate_key returns FIPS 204 expanded ML-DSA private keys; ml-dsa 0.1 has no non-deprecated expanded encoder"
    )]
    let private = key.expanded_key().to_expanded().to_vec();
    (key.verifying_key().encode().to_vec(), private)
}

/// The RustCrypto expanded decoder neither validates the key nor refrains from
/// panicking on malformed bytes, so the import contains panics and requires
/// the decoded key to sign what its derived public key verifies, which fails
/// for a mismatched `tr` or `t0`; OpenSSL refuses such keys.
fn key_pair_from_expanded_for<P: MlDsaParams>(private: &[u8]) -> Result<KeyPair, MldsaFailure> {
    let bytes =
        ExpandedSigningKeyBytes::<P>::try_from(private).map_err(|_| MldsaFailure::InvalidKey)?;
    #[expect(
        deprecated,
        reason = "OTP generate_key/3 imports expanded ML-DSA private keys; ml-dsa 0.1 has no non-deprecated expanded decoder"
    )]
    let pair = catch_unwind(AssertUnwindSafe(|| {
        let key = ExpandedSigningKey::<P>::from_expanded(&bytes);
        let public = key.verifying_key();
        let probe: Signature<P> = key.try_sign(IMPORT_PROBE).ok()?;
        public.verify(IMPORT_PROBE, &probe).ok()?;
        Some((public.encode().to_vec(), key.to_expanded().to_vec()))
    }));
    pair.ok().flatten().ok_or(MldsaFailure::InvalidKey)
}

/// Derives the key pair FIPS 204 defines for a caller-drawn 32-byte seed.
pub(crate) fn key_pair_from_seed(variant: Variant, seed: &[u8; SEED_LEN]) -> KeyPair {
    match variant {
        Variant::MlDsa44 => key_pair_from_seed_for::<MlDsa44>(seed),
        Variant::MlDsa65 => key_pair_from_seed_for::<MlDsa65>(seed),
        Variant::MlDsa87 => key_pair_from_seed_for::<MlDsa87>(seed),
    }
}

/// Imports a supplied expanded private key and derives its public key.
pub(crate) fn key_pair_from_expanded(
    variant: Variant,
    private: &[u8],
) -> Result<KeyPair, MldsaFailure> {
    match variant {
        Variant::MlDsa44 => key_pair_from_expanded_for::<MlDsa44>(private),
        Variant::MlDsa65 => key_pair_from_expanded_for::<MlDsa65>(private),
        Variant::MlDsa87 => key_pair_from_expanded_for::<MlDsa87>(private),
    }
}

fn sign_for<P: MlDsaParams>(
    message: &[u8],
    private: &[u8],
    encoding: PrivateEncoding,
) -> Result<Vec<u8>, MldsaFailure> {
    match encoding {
        PrivateEncoding::Seed => {
            let seed = ml_dsa::Seed::try_from(private).map_err(|_| MldsaFailure::InvalidKey)?;
            let key = SigningKey::<P>::from_seed(&seed);
            let signature: Signature<P> = key.try_sign(message).map_err(|_| MldsaFailure::Sign)?;
            Ok(signature.encode().to_vec())
        }
        PrivateEncoding::Expanded => {
            let bytes = ExpandedSigningKeyBytes::<P>::try_from(private)
                .map_err(|_| MldsaFailure::InvalidKey)?;
            // The RustCrypto expanded decoder can panic on structurally bad
            // caller bytes. Contain that failure at the native argument edge.
            #[expect(
                deprecated,
                reason = "OTP crypto supports {expandedkey, Bin} and raw expanded ML-DSA private keys; ml-dsa 0.1 has no non-deprecated expanded decoder"
            )]
            let signature = catch_unwind(AssertUnwindSafe(|| {
                ExpandedSigningKey::<P>::from_expanded(&bytes)
                    .try_sign(message)
                    .map(|signature: Signature<P>| signature.encode().to_vec())
            }))
            .map_err(|_| MldsaFailure::InvalidKey)?
            .map_err(|_| MldsaFailure::Sign)?;
            Ok(signature)
        }
    }
}

fn verify_for<P: MlDsaParams>(
    message: &[u8],
    signature: &[u8],
    public: &[u8],
) -> Result<bool, MldsaFailure> {
    let bytes = EncodedVerifyingKey::<P>::try_from(public).map_err(|_| MldsaFailure::InvalidKey)?;
    let key = VerifyingKey::<P>::decode(&bytes);
    let Ok(signature) = EncodedSignature::<P>::try_from(signature) else {
        return Ok(false);
    };
    let Some(signature) = Signature::<P>::decode(&signature) else {
        return Ok(false);
    };
    Ok(key.verify(message, &signature).is_ok())
}

pub(crate) fn sign(
    variant: Variant,
    message: &[u8],
    private: &[u8],
    encoding: PrivateEncoding,
) -> Result<Vec<u8>, MldsaFailure> {
    match variant {
        Variant::MlDsa44 => sign_for::<MlDsa44>(message, private, encoding),
        Variant::MlDsa65 => sign_for::<MlDsa65>(message, private, encoding),
        Variant::MlDsa87 => sign_for::<MlDsa87>(message, private, encoding),
    }
}

pub(crate) fn verify(
    variant: Variant,
    message: &[u8],
    signature: &[u8],
    public: &[u8],
) -> Result<bool, MldsaFailure> {
    match variant {
        Variant::MlDsa44 => verify_for::<MlDsa44>(message, signature, public),
        Variant::MlDsa65 => verify_for::<MlDsa65>(message, signature, public),
        Variant::MlDsa87 => verify_for::<MlDsa87>(message, signature, public),
    }
}

#[cfg(test)]
#[path = "mldsa_kat_vectors.rs"]
mod kat_vectors;
