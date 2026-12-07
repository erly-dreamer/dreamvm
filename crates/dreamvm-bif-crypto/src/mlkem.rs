//! ML-KEM FIPS 203 post-quantum KEM helpers behind OTP's `crypto.beam` wrappers.

#[expect(
    deprecated,
    reason = "OTP crypto uses FIPS 203 expanded private key encoding; ml-kem 0.3 has no non-deprecated expanded-key API"
)]
use ml_kem::ExpandedKeyEncoding;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, Encapsulate, KeyExport};

#[derive(Clone, Copy, Debug)]
pub(crate) enum Variant {
    MlKem512,
    MlKem768,
    MlKem1024,
}

impl Variant {
    pub(crate) fn from_atom(name: &str) -> Option<Self> {
        match name {
            "mlkem512" => Some(Self::MlKem512),
            "mlkem768" => Some(Self::MlKem768),
            "mlkem1024" => Some(Self::MlKem1024),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum KemFailure {
    Provider,
}

/// `(public key, expanded private key)` as OTP's `crypto:generate_key/2,3` returns them.
pub(crate) type KeyPair = (Vec<u8>, Vec<u8>);

pub(crate) const SEED_LEN: usize = 64;

/// Bytes of one encoded secret-vector polynomial: 256 coefficients of 12 bits.
const SECRET_POLY_BYTES: usize = 384;
/// The ML-KEM modulus.
const Q: u16 = 3329;

/// The expanded key opens with `ByteEncode12(s)`, and FIPS 203 decodes it
/// only when every coefficient is below `q`, as OpenSSL does when it imports
/// a private key; the `ml-kem` decoder would silently reduce a larger one.
fn check_secret_vector(private: &[u8], secret_len: usize) -> Result<(), KemFailure> {
    let secret = private.get(..secret_len).ok_or(KemFailure::Provider)?;
    let canonical = secret.as_chunks::<3>().0.iter().all(|pair| {
        let first = u16::from(pair[0]) | (u16::from(pair[1] & 0x0f) << 8);
        let second = u16::from(pair[1] >> 4) | (u16::from(pair[2]) << 4);
        first < Q && second < Q
    });
    if canonical {
        Ok(())
    } else {
        Err(KemFailure::Provider)
    }
}

macro_rules! mlkem_ops {
    ($module:ident, $kem:ty, $secret_len:expr) => {{
        use ml_kem::$module::{DecapsulationKey, EncapsulationKey};

        fn key_pair(key: &DecapsulationKey) -> KeyPair {
            #[expect(
                deprecated,
                reason = "OTP crypto:generate_key returns FIPS 203 expanded private keys"
            )]
            let private = key.to_expanded_bytes().to_vec();
            (key.encapsulation_key().to_bytes().to_vec(), private)
        }

        fn from_seed(seed: &[u8; SEED_LEN]) -> KeyPair {
            key_pair(&DecapsulationKey::from_seed(ml_kem::Seed::from(*seed)))
        }

        /// Imports an expanded private key as OpenSSL does: canonical secret
        /// coefficients, the embedded public key and its hash, and a
        /// pairwise-consistency round trip, which the `ml-kem` decoder leaves
        /// unchecked (it reduces a coefficient above `q` and never relates
        /// the secret vector to the public key).
        fn import(private: &[u8]) -> Result<DecapsulationKey, KemFailure> {
            check_secret_vector(private, $secret_len)?;
            let bytes: ml_kem::ExpandedDecapsulationKey<$kem> =
                Array::try_from(private).map_err(|_| KemFailure::Provider)?;
            #[expect(
                deprecated,
                reason = "OTP imports an expanded FIPS 203 decapsulation key"
            )]
            let key =
                DecapsulationKey::from_expanded_bytes(&bytes).map_err(|_| KemFailure::Provider)?;
            let (ciphertext, secret) = key
                .encapsulation_key()
                .encapsulate_deterministic(&ml_kem::B32::default());
            if key.decapsulate(&ciphertext) == secret {
                Ok(key)
            } else {
                Err(KemFailure::Provider)
            }
        }

        fn from_expanded(private: &[u8]) -> Result<KeyPair, KemFailure> {
            Ok(key_pair(&import(private)?))
        }

        fn encapsulate(public: &[u8]) -> KemResult<Encapsulation> {
            let bytes: ml_kem::Key<EncapsulationKey> =
                Array::try_from(public).map_err(|_| KemFailure::Provider)?;
            let key = EncapsulationKey::new(&bytes).map_err(|_| KemFailure::Provider)?;
            let (ciphertext, secret) = key.encapsulate();
            Ok((secret.to_vec(), ciphertext.to_vec()))
        }

        fn decapsulate(private: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, KemFailure> {
            let key = import(private)?;
            // FIPS 203 implicit rejection returns a deterministic secret.
            key.decapsulate_slice(ciphertext)
                .map(|secret| secret.to_vec())
                .map_err(|_| KemFailure::Provider)
        }

        Ops {
            encapsulate,
            decapsulate,
            from_seed,
            from_expanded,
        }
    }};
}

type KemResult<T> = Result<T, KemFailure>;

/// `(shared secret, ciphertext)`.
type Encapsulation = (Vec<u8>, Vec<u8>);

struct Ops {
    encapsulate: fn(&[u8]) -> KemResult<Encapsulation>,
    decapsulate: fn(&[u8], &[u8]) -> KemResult<Vec<u8>>,
    from_seed: fn(&[u8; SEED_LEN]) -> KeyPair,
    from_expanded: fn(&[u8]) -> KemResult<KeyPair>,
}

fn ops_for(variant: Variant) -> Ops {
    match variant {
        Variant::MlKem512 => mlkem_ops!(ml_kem_512, ml_kem::MlKem512, 2 * SECRET_POLY_BYTES),
        Variant::MlKem768 => mlkem_ops!(ml_kem_768, ml_kem::MlKem768, 3 * SECRET_POLY_BYTES),
        Variant::MlKem1024 => mlkem_ops!(ml_kem_1024, ml_kem::MlKem1024, 4 * SECRET_POLY_BYTES),
    }
}

pub(crate) fn encapsulate(variant: Variant, public: &[u8]) -> KemResult<Encapsulation> {
    (ops_for(variant).encapsulate)(public)
}

pub(crate) fn decapsulate(
    variant: Variant,
    private: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, KemFailure> {
    (ops_for(variant).decapsulate)(private, ciphertext)
}

/// Derives the key pair FIPS 203 defines for a caller-drawn 64-byte seed.
pub(crate) fn key_pair_from_seed(variant: Variant, seed: &[u8; SEED_LEN]) -> KeyPair {
    (ops_for(variant).from_seed)(seed)
}

/// Imports an expanded private key, as OpenSSL does for a supplied private
/// key: the encoded public-key hash must match, and the public key follows.
pub(crate) fn key_pair_from_expanded(
    variant: Variant,
    expanded: &[u8],
) -> Result<KeyPair, KemFailure> {
    (ops_for(variant).from_expanded)(expanded)
}

#[cfg(test)]
#[path = "mlkem_kat_vectors.rs"]
mod kat_vectors;
