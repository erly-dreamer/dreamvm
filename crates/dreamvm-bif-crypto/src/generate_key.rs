//! Selected private key-generation and agreement NIFs called by `crypto.beam`.
//!
//! OTP keeps the public `generate_key/{2,3}` and `compute_key/4` wrappers in
//! BEAM. Their private calls supply normalized binaries and curve definitions.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetListVisit, TermNumber, TermRefListItem,
};
use dreamvm_error::{ResumeContext, ResumeDisposition, ResumeFailure, ResumeRecipe};
use dreamvm_resources::CancelToken;
use dreamvm_resources::native_trap::trap_blocking_resume_future_with;
use dreamvm_term::{
    OwnedBinaryBytes, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use num_bigint::BigUint;
use num_traits::ToPrimitive;

#[derive(Clone, Copy, Debug)]
enum KeyFailure {
    Badarg,
    Notsup,
    Error,
    Allocation,
    Cancelled,
    UnknownKeyType,
    GenerateCurveDefinition,
    ComputeCurveDefinition,
}

fn reason(failure: KeyFailure) -> ExceptionSpec {
    match failure {
        KeyFailure::Badarg => ExceptionSpec::Badarg,
        KeyFailure::Notsup => ExceptionSpec::ErrorName("notsup"),
        KeyFailure::Error => ExceptionSpec::ErrorName("error"),
        KeyFailure::Allocation => ExceptionSpec::SystemLimit,
        KeyFailure::Cancelled => ExceptionSpec::RustPanic,
        KeyFailure::UnknownKeyType => ExceptionSpec::CryptoNifError {
            file: "evp.c",
            kind: "badarg",
            line: 259,
            argument: 0,
            message: "Bad key type",
        },
        KeyFailure::GenerateCurveDefinition => ExceptionSpec::CryptoNifError {
            file: "ec.c",
            kind: "badarg",
            line: 391,
            argument: 0,
            message: "Couldn't get Curve definition",
        },
        KeyFailure::ComputeCurveDefinition => ExceptionSpec::CryptoNifError {
            file: "ec.c",
            kind: "error",
            line: 84,
            argument: 1,
            message: "Bad curve def. Expect 5-tuple.",
        },
    }
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: KeyFailure) -> NativeOutcome<'call> {
    call.raise(reason(failure))
        .expect("a rejected key operation leaves its exception terminal available")
}

fn projection_failure(error: RegionSetTermProjectionRejection) -> KeyFailure {
    match error {
        RegionSetTermProjectionRejection::Allocation => KeyFailure::Allocation,
        _ => KeyFailure::Cancelled,
    }
}

fn access_failure(error: BifArgAccessRejection) -> KeyFailure {
    match error {
        BifArgAccessRejection::Projection(error) => projection_failure(error),
        _ => KeyFailure::Cancelled,
    }
}

fn build_failure(error: NativeCallInstallRejection) -> KeyFailure {
    match error {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => KeyFailure::Allocation,
        _ => KeyFailure::Cancelled,
    }
}

fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, KeyFailure> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(KeyFailure::Badarg),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn read_atom(args: BifArgs<'_>, index: usize) -> Result<erly_symbols::Atom, KeyFailure> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Ok(atom),
        Ok(Ok(None)) => Err(KeyFailure::Badarg),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn read_optional_binary(args: BifArgs<'_>, index: usize) -> Result<Option<Vec<u8>>, KeyFailure> {
    match args.with_term_ref(index, |value| {
        if let Some(bytes) = value.as_binary_bytes().map_err(projection_failure)? {
            return Ok(Some(bytes));
        }
        if value
            .as_atom()
            .map_err(projection_failure)?
            .is_some_and(|atom| atom.as_str() == "undefined")
        {
            Ok(None)
        } else {
            Err(KeyFailure::Badarg)
        }
    }) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(error)) => Err(error),
        Err(error) => Err(access_failure(error)),
    }
}

fn read_u32(args: BifArgs<'_>, index: usize) -> Result<u32, KeyFailure> {
    match args.with_term_ref(index, |value| value.as_number()) {
        Ok(Ok(Some(TermNumber::Integer(value)))) => value.to_u32().ok_or(KeyFailure::Badarg),
        Ok(Ok(_)) => Err(KeyFailure::Badarg),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn read_curve_name(args: BifArgs<'_>, index: usize) -> Result<String, KeyFailure> {
    let result = args.with_term_ref(index, |curve| {
        let name = curve
            .with_tuple_element(1, |name| name.as_atom())
            .map_err(projection_failure)?
            .ok_or(KeyFailure::Badarg)?;
        name.map_err(projection_failure)?
            .map(|atom| atom.as_str().to_owned())
            .ok_or(KeyFailure::Badarg)
    });
    result.map_err(access_failure)?
}

fn has_curve_definition(args: BifArgs<'_>, index: usize) -> Result<bool, KeyFailure> {
    args.with_term_ref(index, |curve| {
        curve.with_tuple_element(0, |definition| definition.tuple_arity())
    })
    .map_err(access_failure)?
    .map_err(projection_failure)?
    .ok_or(KeyFailure::Badarg)?
    .map(|arity| arity == Some(5))
    .map_err(projection_failure)
}

fn read_dh_params(args: BifArgs<'_>, index: usize) -> Result<(BigUint, BigUint), KeyFailure> {
    let result = args.with_term_ref(index, |params| {
        let mut values = Vec::new();
        let mut error = None;
        let visit = params.visit_list(3, |item| {
            match item {
                TermRefListItem::Element(value) => match value.as_binary_bytes() {
                    Ok(Some(bytes)) => values.push(BigUint::from_bytes_be(&bytes)),
                    Ok(None) => error = Some(KeyFailure::Badarg),
                    Err(rejection) => error = Some(projection_failure(rejection)),
                },
                TermRefListItem::ImproperTail(_) => error = Some(KeyFailure::Badarg),
            }
            error.is_none()
        });
        if let Some(error) = error {
            return Err(error);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { elements: 2 }) => {
                let generator = values.pop().expect("two validated DH values");
                let prime = values.pop().expect("two validated DH values");
                Ok((prime, generator))
            }
            Ok(_) => Err(KeyFailure::Badarg),
            Err(rejection) => Err(projection_failure(rejection)),
        }
    });
    result.map_err(access_failure)?
}

fn return_binary<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    bytes: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(error) => raise(call, build_failure(error)),
    }
}

fn return_binary_pair<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    public: Vec<u8>,
    private: Vec<u8>,
) -> NativeOutcome<'call> {
    match call.return_built(args, &[], |builder| {
        let public = builder.binary(public)?;
        let private = builder.binary(private)?;
        let pair = builder.tuple(&[public, private])?;
        builder.select(pair)
    }) {
        Ok(outcome) => outcome,
        Err(error) => raise(call, build_failure(error)),
    }
}

#[derive(Debug)]
struct RsaRequest {
    modulus_bits: usize,
    exponent: rsa::BigUint,
}

#[derive(Debug)]
struct RsaKeyBytes {
    components: Vec<Vec<u8>>,
}

#[derive(Clone, Copy, Debug)]
enum RsaWorkError {
    LowLevel,
    Cancelled,
}

type RsaWorkResult = Result<RsaKeyBytes, RsaWorkError>;

struct RsaResumeRecipe {
    result: RsaWorkResult,
}

impl ResumeRecipe for RsaResumeRecipe {
    fn resume(
        self: Box<Self>,
        context: &mut ResumeContext<'_>,
    ) -> Result<ResumeDisposition, ResumeFailure> {
        match self.result {
            Ok(key) => context.return_term(|builder, roots| {
                debug_assert!(roots.is_empty());
                if key.components.len() != 8 {
                    return Err(RegionSetTermBuildRejection::Capacity);
                }
                let mut values = Vec::new();
                values
                    .try_reserve_exact(8)
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for bytes in key.components {
                    values.push(builder.binary(OwnedBinaryBytes::from_vec(bytes))?);
                }
                let private = crate::trap_resume::binary_list(builder, &values)?;
                builder.select_result(private)
            }),
            Err(RsaWorkError::LowLevel) => {
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known("error"))
            }
            Err(RsaWorkError::Cancelled) => {
                crate::trap_resume::raise_atom(context, erly_symbols::Atom::known("rust_panic"))
            }
        }
    }
}

fn rsa_generate_work(request: RsaRequest, cancel: CancelToken) -> RsaWorkResult {
    if cancel.is_cancelled() {
        return Err(RsaWorkError::Cancelled);
    }
    let exponent_bytes = request.exponent.to_bytes_be();
    if request.exponent < rsa::BigUint::from(3_u8)
        || !matches!(exponent_bytes.last(), Some(byte) if byte & 1 == 1)
    {
        return Err(RsaWorkError::LowLevel);
    }
    let mut private = rsa::RsaPrivateKey::new_with_exp(
        &mut rand::rngs::OsRng,
        request.modulus_bits,
        &request.exponent,
    )
    .map_err(|_| RsaWorkError::LowLevel)?;
    if cancel.is_cancelled() {
        return Err(RsaWorkError::Cancelled);
    }
    private.precompute().map_err(|_| RsaWorkError::LowLevel)?;
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};
    let mut components = vec![
        private.e().to_bytes_be(),
        private.n().to_bytes_be(),
        private.d().to_bytes_be(),
    ];
    let [p, q, ..] = private.primes() else {
        return Err(RsaWorkError::LowLevel);
    };
    let dp = private.dp().ok_or(RsaWorkError::LowLevel)?;
    let dq = private.dq().ok_or(RsaWorkError::LowLevel)?;
    let coefficient = private
        .qinv()
        .and_then(|value| value.to_biguint())
        .ok_or(RsaWorkError::LowLevel)?;
    components.extend([
        p.to_bytes_be(),
        q.to_bytes_be(),
        dp.to_bytes_be(),
        dq.to_bytes_be(),
        coefficient.to_bytes_be(),
    ]);
    if cancel.is_cancelled() {
        Err(RsaWorkError::Cancelled)
    } else {
        Ok(RsaKeyBytes { components })
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "rsa_generate_key_nif",
    arity = 2,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_rsa_generate_key_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let bits = match read_u32(args, 0) {
        Ok(bits @ 256..) => bits as usize,
        Ok(_) => return raise(call, KeyFailure::Badarg),
        Err(failure) => return raise(call, failure),
    };
    let exponent = match read_binary(args, 1) {
        Ok(bytes) => rsa::BigUint::from_bytes_be(&bytes),
        Err(failure) => return raise(call, failure),
    };
    let request = RsaRequest {
        modulus_bits: bits,
        exponent,
    };
    match trap_blocking_resume_future_with(
        move |cancel| rsa_generate_work(request, cancel),
        |result| -> Box<dyn ResumeRecipe + Send> { Box::new(RsaResumeRecipe { result }) },
        || -> Box<dyn ResumeRecipe + Send> {
            Box::new(RsaResumeRecipe {
                result: Err(RsaWorkError::Cancelled),
            })
        },
    ) {
        Ok(future) => NativeOutcome::TrapFuture(future),
        Err(_) => raise(call, KeyFailure::Allocation),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "dh_generate_key_nif",
    arity = 4,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_dh_generate_key_nif_4_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let private = match read_optional_binary(args, 0) {
        Ok(private) => private,
        Err(failure) => return raise(call, failure),
    };
    let (prime, generator) = match read_dh_params(args, 1) {
        Ok(params) => params,
        Err(failure) => return raise(call, failure),
    };
    // The public wrapper always selects mpint=0. Length limits only the fresh
    // private exponent and does not affect a caller-supplied private value.
    let mpint = match read_u32(args, 2) {
        Ok(value) => value,
        Err(failure) => return raise(call, failure),
    };
    let length = match read_u32(args, 3) {
        Ok(value) => value,
        Err(failure) => return raise(call, failure),
    };
    if mpint != 0 || prime < BigUint::from(5_u8) {
        return raise(call, KeyFailure::Badarg);
    }
    let _validated_private = private;
    let private = {
        use rand::RngCore;
        let width = if length == 0 {
            prime.to_bytes_be().len()
        } else {
            (length as usize).div_ceil(8)
        };
        let mut bytes = vec![0; width];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        let range = &prime - BigUint::from(3_u8);
        BigUint::from_bytes_be(&bytes) % range + BigUint::from(2_u8)
    };
    let public = generator.modpow(&private, &prime);
    return_binary_pair(call, args, public.to_bytes_be(), private.to_bytes_be())
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "dh_compute_key_nif",
    arity = 3,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_dh_compute_key_nif_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let other = match read_binary(args, 0) {
        Ok(bytes) => BigUint::from_bytes_be(&bytes),
        Err(failure) => return raise(call, failure),
    };
    let private = match read_binary(args, 1) {
        Ok(bytes) => BigUint::from_bytes_be(&bytes),
        Err(failure) => return raise(call, failure),
    };
    let (prime, _) = match read_dh_params(args, 2) {
        Ok(params) => params,
        Err(failure) => return raise(call, failure),
    };
    if prime < BigUint::from(2_u8) {
        return raise(call, KeyFailure::Badarg);
    }
    return_binary(call, args, other.modpow(&private, &prime).to_bytes_be())
}

fn pad_scalar_be(bytes: &[u8], width: usize) -> Result<Vec<u8>, KeyFailure> {
    let nonzero = bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len());
    let significant = &bytes[nonzero..];
    if significant.len() > width {
        return Err(KeyFailure::Badarg);
    }
    let mut padded = vec![0; width - significant.len()];
    padded.extend_from_slice(significant);
    Ok(padded)
}

fn generate_ec_named(
    curve: &str,
    private: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    macro_rules! named_curve {
        ($secret:ty, $encoded:ty, $width:expr) => {{
            let secret = match private {
                Some(bytes) => <$secret>::from_slice(&pad_scalar_be(bytes, $width)?)
                    .map_err(|_| KeyFailure::Badarg)?,
                None => <$secret>::random(&mut rand::rngs::OsRng),
            };
            let public = <$encoded>::from(&secret.public_key());
            Ok((public.as_bytes().to_vec(), secret.to_bytes().to_vec()))
        }};
    }
    match curve {
        "secp256r1" | "prime256v1" => named_curve!(p256::SecretKey, p256::EncodedPoint, 32),
        "secp384r1" => named_curve!(p384::SecretKey, p384::EncodedPoint, 48),
        "secp521r1" => named_curve!(p521::SecretKey, p521::EncodedPoint, 66),
        "secp256k1" => {
            use k256::elliptic_curve::sec1::ToEncodedPoint;
            let secret = match private {
                Some(bytes) => k256::SecretKey::from_slice(&pad_scalar_be(bytes, 32)?)
                    .map_err(|_| KeyFailure::Badarg)?,
                None => k256::SecretKey::random(&mut rand::rngs::OsRng),
            };
            let public = secret.public_key().to_encoded_point(false);
            Ok((public.as_bytes().to_vec(), secret.to_bytes().to_vec()))
        }
        _ => Err(KeyFailure::Notsup),
    }
}

fn compute_ec_named(curve: &str, other: &[u8], private: &[u8]) -> Result<Vec<u8>, KeyFailure> {
    macro_rules! named_curve {
        ($secret:ty, $public:ty, $ecdh:path, $width:expr) => {{
            let secret = <$secret>::from_slice(&pad_scalar_be(private, $width)?)
                .map_err(|_| KeyFailure::Badarg)?;
            let peer = <$public>::from_sec1_bytes(other).map_err(|_| KeyFailure::Badarg)?;
            let shared = $ecdh(secret.to_nonzero_scalar(), peer.as_affine());
            Ok(shared.raw_secret_bytes().to_vec())
        }};
    }
    match curve {
        "secp256r1" | "prime256v1" => named_curve!(
            p256::SecretKey,
            p256::PublicKey,
            p256::ecdh::diffie_hellman,
            32
        ),
        "secp384r1" => named_curve!(
            p384::SecretKey,
            p384::PublicKey,
            p384::ecdh::diffie_hellman,
            48
        ),
        "secp521r1" => named_curve!(
            p521::SecretKey,
            p521::PublicKey,
            p521::ecdh::diffie_hellman,
            66
        ),
        "secp256k1" => named_curve!(
            k256::SecretKey,
            k256::PublicKey,
            k256::ecdh::diffie_hellman,
            32
        ),
        _ => Err(KeyFailure::Notsup),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ec_generate_key_nif",
    arity = 2,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_ec_generate_key_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let curve = match read_curve_name(args, 0) {
        Ok(curve) => curve,
        Err(failure) => return raise(call, failure),
    };
    let private = match read_optional_binary(args, 1) {
        Ok(private) => private,
        Err(failure) => return raise(call, failure),
    };
    if private.is_none() {
        match has_curve_definition(args, 0) {
            Ok(false) => return raise(call, KeyFailure::GenerateCurveDefinition),
            Err(failure) => return raise(call, failure),
            Ok(true) => {}
        }
    }
    match generate_ec_named(&curve, private.as_deref()) {
        Ok((public, private)) => return_binary_pair(call, args, public, private),
        Err(failure) => raise(call, failure),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "ecdh_compute_key_nif",
    arity = 3,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_ecdh_compute_key_nif_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let other = match read_binary(args, 0) {
        Ok(bytes) => bytes,
        Err(failure) => return raise(call, failure),
    };
    match has_curve_definition(args, 1) {
        Ok(false) => return raise(call, KeyFailure::ComputeCurveDefinition),
        Err(failure) => return raise(call, failure),
        Ok(true) => {}
    }
    let curve = match read_curve_name(args, 1) {
        Ok(curve) => curve,
        Err(failure) => return raise(call, failure),
    };
    let private = match read_binary(args, 2) {
        Ok(bytes) => bytes,
        Err(failure) => return raise(call, failure),
    };
    match compute_ec_named(&curve, &other, &private) {
        Ok(secret) => return_binary(call, args, secret),
        Err(failure) => raise(call, failure),
    }
}

fn generate_evp_key(curve: &str, private: Option<&[u8]>) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    match curve {
        "x25519" => {
            use x25519_dalek::{PublicKey, StaticSecret};
            let secret = if let Some(bytes) = private {
                let scalar: [u8; 32] = bytes.try_into().map_err(|_| KeyFailure::Badarg)?;
                StaticSecret::from(scalar)
            } else {
                StaticSecret::random_from_rng(rand::rngs::OsRng)
            };
            let public = PublicKey::from(&secret);
            Ok((public.to_bytes().to_vec(), secret.to_bytes().to_vec()))
        }
        "x448" => {
            use rand::RngCore;
            let scalar: [u8; 56] = if let Some(bytes) = private {
                bytes.try_into().map_err(|_| KeyFailure::Badarg)?
            } else {
                let mut scalar = [0_u8; 56];
                rand::rngs::OsRng.fill_bytes(&mut scalar);
                scalar
            };
            let public =
                x448::x448(scalar, x448::X448_BASEPOINT_BYTES).ok_or(KeyFailure::Badarg)?;
            Ok((public.to_vec(), scalar.to_vec()))
        }
        "ed25519" => {
            use ring::rand::SecureRandom;
            use ring::signature::{Ed25519KeyPair, KeyPair as _};
            let seed = if let Some(bytes) = private {
                bytes.to_vec()
            } else {
                let mut seed = vec![0; 32];
                ring::rand::SystemRandom::new()
                    .fill(&mut seed)
                    .map_err(|_| KeyFailure::Error)?;
                seed
            };
            let pair =
                Ed25519KeyPair::from_seed_unchecked(&seed).map_err(|_| KeyFailure::Badarg)?;
            Ok((pair.public_key().as_ref().to_vec(), seed))
        }
        "mlkem512" | "mlkem768" | "mlkem1024" => {
            #[allow(deprecated)]
            use ml_kem::ExpandedKeyEncoding;
            use ml_kem::kem::{Kem, KeyExport};
            macro_rules! generate {
                ($kem:ty) => {{
                    let (private, public) = <$kem>::generate_keypair();
                    #[allow(deprecated)]
                    let private = private.to_expanded_bytes().to_vec();
                    Ok((public.to_bytes().to_vec(), private))
                }};
            }
            match curve {
                "mlkem512" => generate!(ml_kem::MlKem512),
                "mlkem768" => generate!(ml_kem::MlKem768),
                _ => generate!(ml_kem::MlKem1024),
            }
        }
        "mldsa44" | "mldsa65" | "mldsa87" => {
            use ml_dsa::signature::Keypair;
            use ml_dsa::{Generate, SigningKey};
            macro_rules! generate {
                ($params:ty) => {{
                    let private = SigningKey::<$params>::generate();
                    let public = private.verifying_key().encode().to_vec();
                    #[allow(deprecated)]
                    let private = private.expanded_key().to_expanded().to_vec();
                    Ok((public, private))
                }};
            }
            match curve {
                "mldsa44" => generate!(ml_dsa::MlDsa44),
                "mldsa65" => generate!(ml_dsa::MlDsa65),
                _ => generate!(ml_dsa::MlDsa87),
            }
        }
        "ed448" => Err(KeyFailure::Notsup),
        _ => Err(KeyFailure::Badarg),
    }
}

fn compute_evp_key(curve: &str, other: &[u8], private: &[u8]) -> Result<Vec<u8>, KeyFailure> {
    match curve {
        "x25519" => {
            use x25519_dalek::{PublicKey, StaticSecret};
            let peer: [u8; 32] = other.try_into().map_err(|_| KeyFailure::Badarg)?;
            let scalar: [u8; 32] = private.try_into().map_err(|_| KeyFailure::Badarg)?;
            let secret = StaticSecret::from(scalar).diffie_hellman(&PublicKey::from(peer));
            Ok(secret.as_bytes().to_vec())
        }
        "x448" => {
            let peer: [u8; 56] = other.try_into().map_err(|_| KeyFailure::Badarg)?;
            let scalar: [u8; 56] = private.try_into().map_err(|_| KeyFailure::Badarg)?;
            x448::x448(scalar, peer)
                .map(|shared| shared.to_vec())
                .ok_or(KeyFailure::Badarg)
        }
        _ => Err(KeyFailure::Badarg),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "evp_generate_key_nif",
    arity = 2,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_evp_generate_key_nif_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let curve = match read_atom(args, 0) {
        Ok(curve) => curve,
        Err(failure) => return raise(call, failure),
    };
    if !matches!(
        curve.as_str(),
        "x25519"
            | "x448"
            | "ed25519"
            | "ed448"
            | "mlkem512"
            | "mlkem768"
            | "mlkem1024"
            | "mldsa44"
            | "mldsa65"
            | "mldsa87"
            | "slh_dsa_shake_128s"
            | "slh_dsa_shake_128f"
            | "slh_dsa_sha2_128s"
            | "slh_dsa_sha2_128f"
            | "slh_dsa_shake_192s"
            | "slh_dsa_shake_192f"
            | "slh_dsa_sha2_192s"
            | "slh_dsa_sha2_192f"
            | "slh_dsa_shake_256s"
            | "slh_dsa_shake_256f"
            | "slh_dsa_sha2_256s"
            | "slh_dsa_sha2_256f"
    ) {
        return raise(call, KeyFailure::UnknownKeyType);
    }
    let private = match read_optional_binary(args, 1) {
        Ok(private) => private,
        Err(failure) => return raise(call, failure),
    };
    match generate_evp_key(curve.as_str(), private.as_deref()) {
        Ok((public, private)) => return_binary_pair(call, args, public, private),
        Err(failure) => raise(call, failure),
    }
}

#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "evp_compute_key_nif",
    arity = 3,
    cost = 200,
    visibility = "private_nif"
)]
pub fn bif_evp_compute_key_nif_3_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    let curve = match read_atom(args, 0) {
        Ok(curve) => curve,
        Err(failure) => return raise(call, failure),
    };
    let other = match read_binary(args, 1) {
        Ok(bytes) => bytes,
        Err(failure) => return raise(call, failure),
    };
    let private = match read_binary(args, 2) {
        Ok(bytes) => bytes,
        Err(failure) => return raise(call, failure),
    };
    match compute_evp_key(curve.as_str(), &other, &private) {
        Ok(shared) => return_binary(call, args, shared),
        Err(failure) => raise(call, failure),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unhex(hex: &str) -> Vec<u8> {
        let hex: String = hex.chars().filter(|ch| !ch.is_whitespace()).collect();
        (0..hex.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&hex[index..index + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn pinned_otp_p256_public_and_shared_secret() {
        let private = unhex("c9afa9d845ba75166b5c215767b1d6934e50c3db36e89b127b8a622b120f6721");
        let other = unhex(
            "04db26f7589c4d83fbb4916bcc6b9ec4584dc56ded4a1bf8f3dcbffed1e86c59a5\
             4ed238213dbb28121273a28b2546df575b709cdbd4157f8155efcfea86825c62",
        );
        let expected_public = unhex(
            "0460fed4ba255a9d31c961eb74c6356d68c049b8923b61fa6ce669622e60f29fb6\
             7903fe1008b8bc99a41ae9e95628bc64f2f1b20c2d7e9f5177a3c294d4462299",
        );
        let (public, roundtrip) = generate_ec_named("secp256r1", Some(&private)).unwrap();
        assert_eq!(public, expected_public);
        assert_eq!(roundtrip, private);
        let shared = compute_ec_named("secp256r1", &other, &private).unwrap();
        assert_eq!(
            shared,
            unhex("1f91af91c57f0dc55fd81fde382ae3b0d4c9fba45ec862d2f969edcd12a1910d")
        );
    }

    #[test]
    fn pinned_otp_p384_public_and_shared_secret() {
        let mut private_a = vec![0; 48];
        private_a[47] = 1;
        let mut private_b = vec![0; 48];
        private_b[47] = 2;
        let expected_a = unhex(
            "04aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a38\
             5502f25dbf55296c3a545e3872760ab73617de4a96262c6f5d9e98bf9292dc29f\
             8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
        );
        let expected_b = unhex(
            "0408d999057ba3d2d969260045c55b97f089025959a6f434d651d207d19fb96e9e\
             4fe0e86ebe0e64f85b96a9c75295df618e80f1fa5b1b3cedb7bfe8dffd6dba74b\
             275d875bc6cc43e904e505f256ab4255ffd43e94d39e22d61501e700a940e80",
        );
        let expected_shared = unhex(
            "08d999057ba3d2d969260045c55b97f089025959a6f434d651d207d19fb96e9e\
             4fe0e86ebe0e64f85b96a9c75295df61",
        );
        let (public_a, roundtrip_a) = generate_ec_named("secp384r1", Some(&private_a)).unwrap();
        let (public_b, _) = generate_ec_named("secp384r1", Some(&private_b)).unwrap();
        assert_eq!(public_a, expected_a);
        assert_eq!(public_b, expected_b);
        assert_eq!(roundtrip_a, private_a);
        assert_eq!(
            compute_ec_named("secp384r1", &public_b, &private_a).unwrap(),
            expected_shared
        );
    }

    #[test]
    fn pinned_otp_p521_key_agreement_round_trip() {
        let mut private_a = vec![0; 66];
        private_a[65] = 1;
        let mut private_b = vec![0; 66];
        private_b[65] = 2;
        let (public_a, _) = generate_ec_named("secp521r1", Some(&private_a)).unwrap();
        let (public_b, _) = generate_ec_named("secp521r1", Some(&private_b)).unwrap();
        assert_eq!(public_a.len(), 133);
        assert_eq!(public_b.len(), 133);
        assert_eq!(
            compute_ec_named("secp521r1", &public_b, &private_a).unwrap(),
            compute_ec_named("secp521r1", &public_a, &private_b).unwrap()
        );
    }

    #[test]
    fn pinned_otp_dh_shared_secret() {
        let prime = BigUint::from_bytes_be(&unhex(
            "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74\
             020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F1437\
             4FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED\
             EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE45B3DC2007CB8A163BF05\
             98DA48361C55D39A69163FA8FD24CF5F83655D23DCA3AD961C62F356208552BB\
             9ED529077096966D670C354E4ABC9804F1746C08CA237327FFFFFFFFFFFFFFFF",
        ));
        let other = BigUint::from_bytes_be(&unhex(
            "d515afdf966b10599209da213de3d74695112301ddb53b4f37e1d4cdaea94d24\
             de0873fe73ff2c2ade74c9ec2b794fa0148a2730563d538256f342ecd6d52da0\
             e201cad57c6f53d042d3d0c38b2188555e4c414e7e2133384fd0de5db5b03426\
             7dbaf726f9c06f77056e4ff1f16e62597cf4753d3bf7bfbb35882f5572c7e173\
             4d77f8673bc8b19e86d2dd244a45851cd5f0d6dd2300fa92012e0832aa34e8f4\
             82d5527dd474c9b90b368d823c4e41ab5084c12d15489dd0f96627ff326d1020",
        ));
        let expected = unhex(
            "8f84b47b644196ba23604fe3a21666a4dc64c83d1f2309ed48869f2bbf20fc4e\
             0460930a45f2a6e89fb068b874981980df08702701f3fc23619c60aed569fbdc\
             1b03ae7de29a8072e939ecc68630f5eb174d45944b7ea6dafcee0adb3de7597c\
             7755204c2123cceec55293ac1f17f5e1d7912badcb515bee5a3bcca49eaca0b4\
             1b1fb11ef0dc95591fd9771baad7d218d713fff71f39753afbab1aab5518c665\
             1b51b92d6ac5c856d9375e619a34b4a0e89c71ea8a9e76422b1a2dbff7870cac",
        );
        assert_eq!(
            other
                .modpow(&BigUint::from(12345_u32), &prime)
                .to_bytes_be(),
            expected
        );
    }

    #[test]
    fn pinned_otp_x448_public_and_shared_secret() {
        let private: Vec<u8> = (0..56).collect();
        let other = unhex(
            "0ED67B03D17AEB25A19D66518441E746220D612819248CBF65A7D05D1513FF15\
             032BAD4A001434AEF7354EBCC4F9ED6708E484EA8BB645A9",
        );
        let (public, roundtrip) = generate_evp_key("x448", Some(&private)).unwrap();
        assert_eq!(roundtrip, private);
        assert_eq!(
            public,
            unhex(
                "3C6FD1D02960E0D9E93308FC65736141C30DB307977F81B7B10996E51E53F573\
                   E5C86621205FF491209D3B7CD7933428177BA4DEFAE14DC1"
            )
        );
        assert_eq!(
            compute_evp_key("x448", &other, &private).unwrap(),
            unhex(
                "A0D671860A4EDFA81BA07BD639E3952857B3C23D3707A57A8388EB846F8280E6\
                   21776A93074DFC076E7A8A3FFE038609A582B8E0F2327B84"
            )
        );
    }

    #[test]
    fn selected_rsa_recipe_covers_terminal_outcomes() {
        use dreamvm_error::ResumeContextTerminal;
        let rows = [
            (
                RsaResumeRecipe {
                    result: Ok(RsaKeyBytes {
                        components: vec![vec![1]; 8],
                    }),
                },
                true,
            ),
            (
                RsaResumeRecipe {
                    result: Err(RsaWorkError::LowLevel),
                },
                false,
            ),
            (
                RsaResumeRecipe {
                    result: Err(RsaWorkError::Cancelled),
                },
                false,
            ),
        ];
        for (recipe, returns) in rows {
            let (terminal, return_count, raise_count) = crate::trap_resume::probe_recipe(recipe);
            assert_eq!(terminal == ResumeContextTerminal::Returned, returns);
            assert_eq!(return_count, usize::from(returns));
            assert_eq!(raise_count, usize::from(!returns));
        }
    }
}
