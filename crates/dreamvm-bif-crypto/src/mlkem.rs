//! Selected ML-KEM private NIFs called by the public crypto.beam wrappers.
//!
//! OTP 29.0.5 registers encapsulate_key_nif/2 and decapsulate_key_nif/3 as
//! ordinary NIFs. They consume raw FIPS 203 encapsulation keys, expanded
//! decapsulation keys, and ciphertexts. The selected RustCrypto provider keeps
//! those byte layouts and returns the same secret/ciphertext ordering.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};
#[allow(deprecated)]
use ml_kem::ExpandedKeyEncoding;
use ml_kem::array::Array;
use ml_kem::kem::{Decapsulate, Encapsulate};

#[derive(Clone, Copy, Debug)]
enum Variant {
    MlKem512,
    MlKem768,
    MlKem1024,
}

impl Variant {
    fn from_atom(name: &str) -> Option<Self> {
        match name {
            "mlkem512" => Some(Self::MlKem512),
            "mlkem768" => Some(Self::MlKem768),
            "mlkem1024" => Some(Self::MlKem1024),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum KemFailure {
    Provider,
    Allocation,
    Cancelled,
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: KemFailure) -> NativeOutcome<'call> {
    let reason = match failure {
        // OTP's evp.c and pkey.c use EXCP_ERROR and EXCP_ERROR_N here. The
        // selected structured reason object remains a cross-layer EEP-54 gap.
        KemFailure::Provider => ExceptionSpec::ErrorName("error"),
        KemFailure::Allocation => ExceptionSpec::SystemLimit,
        KemFailure::Cancelled => ExceptionSpec::RustPanic,
    };
    call.raise(reason)
        .expect("rejected ML-KEM call retains its exception terminal")
}

fn projection_failure(error: RegionSetTermProjectionRejection) -> KemFailure {
    match error {
        RegionSetTermProjectionRejection::Allocation => KemFailure::Allocation,
        _ => KemFailure::Cancelled,
    }
}

fn access_failure(error: BifArgAccessRejection) -> KemFailure {
    match error {
        BifArgAccessRejection::Projection(error) => projection_failure(error),
        _ => KemFailure::Cancelled,
    }
}

fn build_failure(error: NativeCallInstallRejection) -> KemFailure {
    match error {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => KemFailure::Allocation,
        _ => KemFailure::Cancelled,
    }
}

fn read_variant(args: BifArgs<'_>) -> Result<Variant, KemFailure> {
    match args.with_term_ref(0, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Variant::from_atom(atom.as_str()).ok_or(KemFailure::Provider),
        Ok(Ok(None)) => Err(KemFailure::Provider),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, KemFailure> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(KemFailure::Provider),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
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
            #[allow(deprecated)]
            let bytes: ml_kem::ExpandedDecapsulationKey<$kem> =
                Array::try_from(private).map_err(|_| KemFailure::Provider)?;
            #[allow(deprecated)]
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

fn encapsulate(variant: Variant, public: &[u8]) -> Result<(Vec<u8>, Vec<u8>), KemFailure> {
    (ops_for(variant).0)(public)
}

fn decapsulate(variant: Variant, private: &[u8], ciphertext: &[u8]) -> Result<Vec<u8>, KemFailure> {
    (ops_for(variant).1)(private, ciphertext)
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "encapsulate_key_nif",
    arity = 2,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_encapsulate_key_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let variant = match read_variant(args) {
        Ok(variant) => variant,
        Err(failure) => return raise(call, failure),
    };
    let public = match read_binary(args, 1) {
        Ok(public) => public,
        Err(failure) => return raise(call, failure),
    };
    let (secret, ciphertext) = match encapsulate(variant, &public) {
        Ok(pair) => pair,
        Err(failure) => return raise(call, failure),
    };
    match call.return_built(args, &[], |builder| {
        let secret = builder.binary(secret)?;
        let ciphertext = builder.binary(ciphertext)?;
        let pair = builder.tuple(&[secret, ciphertext])?;
        builder.select(pair)
    }) {
        Ok(outcome) => outcome,
        Err(error) => raise(call, build_failure(error)),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "decapsulate_key_nif",
    arity = 3,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_decapsulate_key_nif_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let variant = match read_variant(args) {
        Ok(variant) => variant,
        Err(failure) => return raise(call, failure),
    };
    let private = match read_binary(args, 1) {
        Ok(private) => private,
        Err(failure) => return raise(call, failure),
    };
    let ciphertext = match read_binary(args, 2) {
        Ok(ciphertext) => ciphertext,
        Err(failure) => return raise(call, failure),
    };
    let secret = match decapsulate(variant, &private, &ciphertext) {
        Ok(secret) => secret,
        Err(failure) => return raise(call, failure),
    };
    match call.return_binary(args, secret) {
        Ok(outcome) => outcome,
        Err(error) => raise(call, build_failure(error)),
    }
}

#[cfg(test)]
#[path = "mlkem_kat_vectors.rs"]
mod kat_vectors;
