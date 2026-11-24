//! ML-KEM FIPS 203 post-quantum KEM helpers behind OTP's `crypto.beam` wrappers.

#[expect(
    deprecated,
    reason = "OTP crypto uses FIPS 203 expanded private key encoding; ml-kem 0.3 has no non-deprecated expanded-key API"
)]
use ml_kem::ExpandedKeyEncoding;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, Encapsulate};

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

macro_rules! mlkem_ops {
    ($module:ident, $kem:ty) => {{
        use ml_kem::$module::{DecapsulationKey, EncapsulationKey};

        fn encapsulate(public: &[u8]) -> Result<(Vec<u8>, Vec<u8>), KemFailure> {
            let bytes: ml_kem::Key<EncapsulationKey> =
                Array::try_from(public).map_err(|_| KemFailure::Provider)?;
            let key = EncapsulationKey::new(&bytes).map_err(|_| KemFailure::Provider)?;
            let (ciphertext, secret) = key.encapsulate();
            Ok((secret.to_vec(), ciphertext.to_vec()))
        }

        fn decapsulate(private: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, KemFailure> {
            let bytes: ml_kem::ExpandedDecapsulationKey<$kem> =
                Array::try_from(private).map_err(|_| KemFailure::Provider)?;
            #[expect(
                deprecated,
                reason = "OTP decapsulate_key/3 supplies expanded FIPS 203 decapsulation keys"
            )]
            let key =
                DecapsulationKey::from_expanded_bytes(&bytes).map_err(|_| KemFailure::Provider)?;
            // FIPS 203 implicit rejection returns a deterministic secret.
            key.decapsulate_slice(ciphertext)
                .map(|secret| secret.to_vec())
                .map_err(|_| KemFailure::Provider)
        }

        (
            encapsulate as fn(&[u8]) -> Result<(Vec<u8>, Vec<u8>), KemFailure>,
            decapsulate as fn(&[u8], &[u8]) -> Result<Vec<u8>, KemFailure>,
        )
    }};
}

type Ops = (
    fn(&[u8]) -> Result<(Vec<u8>, Vec<u8>), KemFailure>,
    fn(&[u8], &[u8]) -> Result<Vec<u8>, KemFailure>,
);

fn ops_for(variant: Variant) -> Ops {
    match variant {
        Variant::MlKem512 => mlkem_ops!(ml_kem_512, ml_kem::MlKem512),
        Variant::MlKem768 => mlkem_ops!(ml_kem_768, ml_kem::MlKem768),
        Variant::MlKem1024 => mlkem_ops!(ml_kem_1024, ml_kem::MlKem1024),
    }
}

pub(crate) fn encapsulate(
    variant: Variant,
    public: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), KemFailure> {
    (ops_for(variant).0)(public)
}

pub(crate) fn decapsulate(
    variant: Variant,
    private: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, KemFailure> {
    (ops_for(variant).1)(private, ciphertext)
}

#[cfg(test)]
#[path = "mlkem_kat_vectors.rs"]
mod kat_vectors;
