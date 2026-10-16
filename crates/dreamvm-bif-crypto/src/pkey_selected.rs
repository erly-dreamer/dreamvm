//! Lexical owner of OTP's shared private pkey sign and verify NIFs.
//!
//! The public sign/verify arities remain in crypto.beam. This module admits
//! their normalized arguments as typed resident projections before dispatching
//! the RSA, DSS, ECDSA, EdDSA, or ML-DSA operation.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetListVisit, RegionSetTermWalkControl, RegionSetTermWalkEdge,
    RegionSetTermWalkVisit, TermRef, TermRefListItem, TermRefWalkEvent,
};
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};

#[derive(Clone, Copy, Debug)]
enum PkeyFailure {
    Badarg,
    BadDigestType(i64),
    BadDigestList,
    ExpectedDigestHead,
    BadDigestElement,
    BadDigestSize,
    UnknownAlgorithm,
    Notsup,
    Provider,
    Allocation,
    Cancelled,
}

fn exception(failure: PkeyFailure) -> ExceptionSpec {
    match failure {
        PkeyFailure::Badarg => ExceptionSpec::Badarg,
        PkeyFailure::BadDigestType(argument) => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 278,
            argument,
            message: "Bad digest type",
        },
        PkeyFailure::BadDigestList => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 329,
            argument: 2,
            message: "Bad list",
        },
        PkeyFailure::ExpectedDigestHead => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 331,
            argument: 2,
            message: "Expected 'digest' as head",
        },
        PkeyFailure::BadDigestElement => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 333,
            argument: 2,
            message: "Bad 2nd element in list",
        },
        PkeyFailure::BadDigestSize => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "badarg",
            line: 338,
            argument: 2,
            message: "Bad binary size for the algorithm",
        },
        PkeyFailure::UnknownAlgorithm => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind: "error",
            line: 616,
            argument: -1,
            message: "Can't create PKEY_CTX from name",
        },
        PkeyFailure::Notsup => ExceptionSpec::ErrorName("notsup"),
        PkeyFailure::Provider => ExceptionSpec::ErrorName("error"),
        PkeyFailure::Allocation => ExceptionSpec::SystemLimit,
        PkeyFailure::Cancelled => ExceptionSpec::RustPanic,
    }
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: PkeyFailure) -> NativeOutcome<'call> {
    call.raise(exception(failure))
        .expect("rejected private pkey NIF retains its exception terminal")
}

fn projection_failure(error: RegionSetTermProjectionRejection) -> PkeyFailure {
    match error {
        RegionSetTermProjectionRejection::Allocation => PkeyFailure::Allocation,
        _ => PkeyFailure::Cancelled,
    }
}

fn access_failure(error: BifArgAccessRejection) -> PkeyFailure {
    match error {
        BifArgAccessRejection::Projection(error) => projection_failure(error),
        _ => PkeyFailure::Cancelled,
    }
}

fn build_failure(error: NativeCallInstallRejection) -> PkeyFailure {
    match error {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => PkeyFailure::Allocation,
        _ => PkeyFailure::Cancelled,
    }
}

fn backend_failure(error: crate::backend::BackendFailure) -> PkeyFailure {
    match error {
        #[cfg(feature = "c-openssl")]
        crate::backend::BackendFailure::Badarg => PkeyFailure::Badarg,
        crate::backend::BackendFailure::Notsup => PkeyFailure::Notsup,
    }
}

fn atom_at(args: BifArgs<'_>, index: usize) -> Result<String, PkeyFailure> {
    match args.with_term_ref(index, |value| value.as_atom()) {
        Ok(Ok(Some(atom))) => Ok(atom.as_str().to_owned()),
        Ok(Ok(None)) => Err(PkeyFailure::Badarg),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn binary_at(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, PkeyFailure> {
    match args.with_term_ref(index, |value| value.as_binary_bytes()) {
        Ok(Ok(Some(bytes))) => Ok(bytes),
        Ok(Ok(None)) => Err(PkeyFailure::Badarg),
        Ok(Err(error)) => Err(projection_failure(error)),
        Err(error) => Err(access_failure(error)),
    }
}

fn copy_iodata(root: TermRef<'_>) -> Result<Vec<u8>, PkeyFailure> {
    let mut bytes = Vec::new();
    let mut failure = None;
    let visit = root.walk_selected(|event| {
        let TermRefWalkEvent::Enter { edge, value } = event else {
            return RegionSetTermWalkControl::Skip;
        };
        let class = match value.class() {
            Ok(class) => class,
            Err(error) => {
                failure = Some(projection_failure(error));
                return RegionSetTermWalkControl::Stop;
            }
        };
        match class {
            LexicalTermClass::ListCell => RegionSetTermWalkControl::ListCell,
            LexicalTermClass::Nil => RegionSetTermWalkControl::Skip,
            LexicalTermClass::Integer if edge == RegionSetTermWalkEdge::ListHead => {
                match value.as_small() {
                    Some(byte @ 0..=255) => {
                        if bytes.try_reserve(1).is_err() {
                            failure = Some(PkeyFailure::Allocation);
                            return RegionSetTermWalkControl::Stop;
                        }
                        bytes.push(byte as u8);
                    }
                    _ => {
                        failure = Some(PkeyFailure::Badarg);
                        return RegionSetTermWalkControl::Stop;
                    }
                }
                RegionSetTermWalkControl::Skip
            }
            LexicalTermClass::Binary { .. } => {
                match value.as_binary_bytes() {
                    Ok(Some(chunk)) => {
                        if bytes.try_reserve(chunk.len()).is_err() {
                            failure = Some(PkeyFailure::Allocation);
                            return RegionSetTermWalkControl::Stop;
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok(None) => failure = Some(PkeyFailure::Badarg),
                    Err(error) => failure = Some(projection_failure(error)),
                }
                if failure.is_some() {
                    RegionSetTermWalkControl::Stop
                } else {
                    RegionSetTermWalkControl::Skip
                }
            }
            _ => {
                failure = Some(PkeyFailure::Badarg);
                RegionSetTermWalkControl::Stop
            }
        }
    });
    if let Some(failure) = failure {
        return Err(failure);
    }
    match visit {
        Ok(RegionSetTermWalkVisit::Complete { .. }) => Ok(bytes),
        Ok(_) => Err(PkeyFailure::Badarg),
        Err(error) => Err(projection_failure(error)),
    }
}

#[derive(Clone, Debug)]
struct SignInput {
    bytes: Vec<u8>,
    prehashed: bool,
}

fn read_input(args: BifArgs<'_>, index: usize) -> Result<SignInput, PkeyFailure> {
    let result = args.with_term_ref(index, |root| {
        let arity = root.tuple_arity().map_err(projection_failure)?;
        if let Some(arity) = arity {
            if arity != 2 {
                return Err(PkeyFailure::BadDigestList);
            }
            let tag = root
                .with_tuple_element(0, |value| value.as_atom())
                .map_err(projection_failure)?
                .ok_or(PkeyFailure::Badarg)?
                .map_err(projection_failure)?
                .ok_or(PkeyFailure::ExpectedDigestHead)?;
            if tag.as_str() != "digest" {
                return Err(PkeyFailure::ExpectedDigestHead);
            }
            let bytes = root
                .with_tuple_element(1, copy_iodata)
                .map_err(projection_failure)?
                .ok_or(PkeyFailure::BadDigestElement)?
                .map_err(|failure| match failure {
                    PkeyFailure::Badarg => PkeyFailure::BadDigestElement,
                    other => other,
                })?;
            Ok(SignInput {
                bytes,
                prehashed: true,
            })
        } else {
            Ok(SignInput {
                bytes: copy_iodata(root)?,
                prehashed: false,
            })
        }
    });
    result.map_err(access_failure)?
}

fn read_binary_list(
    args: BifArgs<'_>,
    index: usize,
    max: usize,
) -> Result<Vec<Vec<u8>>, PkeyFailure> {
    let result = args.with_term_ref(index, |root| {
        let mut parts = Vec::new();
        let mut failure = None;
        let visit = root.visit_list(max + 1, |item| {
            match item {
                TermRefListItem::Element(value) => match value.as_binary_bytes() {
                    Ok(Some(bytes)) => parts.push(bytes),
                    Ok(None) => failure = Some(PkeyFailure::Badarg),
                    Err(error) => failure = Some(projection_failure(error)),
                },
                TermRefListItem::ImproperTail(_) => failure = Some(PkeyFailure::Badarg),
            }
            failure.is_none()
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { elements }) if elements <= max => Ok(parts),
            Ok(_) => Err(PkeyFailure::Badarg),
            Err(error) => Err(projection_failure(error)),
        }
    });
    result.map_err(access_failure)?
}

fn read_mldsa_private(
    args: BifArgs<'_>,
    index: usize,
) -> Result<(crate::mldsa::PrivateEncoding, Vec<u8>), PkeyFailure> {
    let result = args.with_term_ref(index, |root| {
        if let Some(bytes) = root.as_binary_bytes().map_err(projection_failure)? {
            return Ok((crate::mldsa::PrivateEncoding::Expanded, bytes));
        }
        if root.tuple_arity().map_err(projection_failure)? != Some(2) {
            return Err(PkeyFailure::Badarg);
        }
        let kind = root
            .with_tuple_element(0, |value| value.as_atom())
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?;
        let kind = match kind.as_str() {
            "seed" => crate::mldsa::PrivateEncoding::Seed,
            "expandedkey" => crate::mldsa::PrivateEncoding::Expanded,
            _ => return Err(PkeyFailure::Badarg),
        };
        let bytes = root
            .with_tuple_element(1, |value| value.as_binary_bytes())
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?;
        Ok((kind, bytes))
    });
    result.map_err(access_failure)?
}

fn digest_len(name: &str) -> Option<usize> {
    match name {
        "md4" | "md5" => Some(16),
        "ripemd160" | "sha" => Some(20),
        "sha224" | "sha512_224" | "sha3_224" => Some(28),
        "sha256" | "sha512_256" | "sha3_256" | "blake2s" | "sm3" => Some(32),
        "sha384" | "sha3_384" => Some(48),
        "sha512" | "sha3_512" | "blake2b" => Some(64),
        _ => None,
    }
}

fn check_digest(algorithm: &str, digest: &str) -> Result<(), PkeyFailure> {
    if algorithm == "eddsa"
        || (digest == "none"
            && (algorithm == "rsa" || crate::mldsa::Variant::from_atom(algorithm).is_some()))
        || digest_len(digest).is_some()
    {
        Ok(())
    } else {
        Err(PkeyFailure::BadDigestType(1))
    }
}

fn check_prehashed_size(digest: &str, input: &SignInput) -> Result<(), PkeyFailure> {
    if input.prehashed && digest != "none" {
        let expected = digest_len(digest).ok_or(PkeyFailure::BadDigestType(1))?;
        if input.bytes.len() != expected {
            return Err(PkeyFailure::BadDigestSize);
        }
    }
    Ok(())
}

fn resolve_input(algorithm: &str, digest: &str, input: SignInput) -> Result<Vec<u8>, PkeyFailure> {
    if algorithm == "eddsa" {
        return Ok(input.bytes);
    }
    if digest == "none"
        && (algorithm == "rsa" || crate::mldsa::Variant::from_atom(algorithm).is_some())
    {
        return Ok(input.bytes);
    }
    digest_len(digest).ok_or(PkeyFailure::BadDigestType(1))?;
    check_prehashed_size(digest, &input)?;
    if input.prehashed {
        return Ok(input.bytes);
    }
    use digest::Digest;
    let bytes = input.bytes.as_slice();
    Ok(match digest {
        "sha" => sha1::Sha1::digest(bytes).to_vec(),
        "sha224" => sha2::Sha224::digest(bytes).to_vec(),
        "sha256" => sha2::Sha256::digest(bytes).to_vec(),
        "sha384" => sha2::Sha384::digest(bytes).to_vec(),
        "sha512" => sha2::Sha512::digest(bytes).to_vec(),
        "sha512_224" => sha2::Sha512_224::digest(bytes).to_vec(),
        "sha512_256" => sha2::Sha512_256::digest(bytes).to_vec(),
        "sha3_224" => sha3::Sha3_224::digest(bytes).to_vec(),
        "sha3_256" => sha3::Sha3_256::digest(bytes).to_vec(),
        "sha3_384" => sha3::Sha3_384::digest(bytes).to_vec(),
        "sha3_512" => sha3::Sha3_512::digest(bytes).to_vec(),
        "md4" => md4::Md4::digest(bytes).to_vec(),
        "md5" => md5::Md5::digest(bytes).to_vec(),
        "ripemd160" => ripemd::Ripemd160::digest(bytes).to_vec(),
        "sm3" => sm3::Sm3::digest(bytes).to_vec(),
        "blake2s" => blake2::Blake2s256::digest(bytes).to_vec(),
        "blake2b" => blake2::Blake2b512::digest(bytes).to_vec(),
        _ => return Err(PkeyFailure::Badarg),
    })
}

fn read_ec_key(args: BifArgs<'_>, index: usize) -> Result<(String, Vec<u8>), PkeyFailure> {
    let result = args.with_term_ref(index, |root| {
        if root.tuple_arity().map_err(projection_failure)? != Some(2) {
            return Err(PkeyFailure::Badarg);
        }
        let curve = root
            .with_tuple_element(0, |params| {
                params
                    .with_tuple_element(1, |name| name.as_atom())
                    .map_err(projection_failure)?
                    .ok_or(PkeyFailure::Badarg)?
                    .map_err(projection_failure)?
                    .map(|atom| atom.as_str().to_owned())
                    .ok_or(PkeyFailure::Badarg)
            })
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)??;
        let key = root
            .with_tuple_element(1, |value| value.as_binary_bytes())
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?
            .map_err(projection_failure)?
            .ok_or(PkeyFailure::Badarg)?;
        Ok((curve, key))
    });
    result.map_err(access_failure)?
}

fn read_eddsa_key(args: BifArgs<'_>, index: usize) -> Result<(String, Vec<u8>), PkeyFailure> {
    let result = args.with_term_ref(index, |root| {
        let mut key = None;
        let mut curve = None;
        let mut failure = None;
        let mut ordinal = 0;
        let visit = root.visit_list(3, |item| {
            match item {
                TermRefListItem::Element(value) => {
                    match ordinal {
                        0 => match value.as_binary_bytes() {
                            Ok(bytes) => key = bytes,
                            Err(error) => failure = Some(projection_failure(error)),
                        },
                        1 => match value.as_atom() {
                            Ok(atom) => curve = atom.map(|atom| atom.as_str().to_owned()),
                            Err(error) => failure = Some(projection_failure(error)),
                        },
                        _ => failure = Some(PkeyFailure::Badarg),
                    }
                    ordinal += 1;
                }
                TermRefListItem::ImproperTail(_) => failure = Some(PkeyFailure::Badarg),
            }
            failure.is_none()
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { elements: 2 }) => Ok((
                curve.ok_or(PkeyFailure::Badarg)?,
                key.ok_or(PkeyFailure::Badarg)?,
            )),
            Ok(_) => Err(PkeyFailure::Badarg),
            Err(error) => Err(projection_failure(error)),
        }
    });
    result.map_err(access_failure)?
}

fn read_rsa_private(args: BifArgs<'_>, index: usize) -> Result<rsa::RsaPrivateKey, PkeyFailure> {
    let parts = read_binary_list(args, index, 16)?;
    if parts.len() < 3 {
        return Err(PkeyFailure::Badarg);
    }
    let e = rsa::BigUint::from_bytes_be(&parts[0]);
    let n = rsa::BigUint::from_bytes_be(&parts[1]);
    let d = rsa::BigUint::from_bytes_be(&parts[2]);
    let primes = if parts.len() >= 5 {
        vec![
            rsa::BigUint::from_bytes_be(&parts[3]),
            rsa::BigUint::from_bytes_be(&parts[4]),
        ]
    } else {
        Vec::new()
    };
    rsa::RsaPrivateKey::from_components(n, e, d, primes).map_err(|_| PkeyFailure::Badarg)
}

fn read_rsa_public(args: BifArgs<'_>, index: usize) -> Result<rsa::RsaPublicKey, PkeyFailure> {
    let parts = read_binary_list(args, index, 2)?;
    if parts.len() != 2 {
        return Err(PkeyFailure::Badarg);
    }
    let e = rsa::BigUint::from_bytes_be(&parts[0]);
    let n = rsa::BigUint::from_bytes_be(&parts[1]);
    rsa::RsaPublicKey::new(n, e).map_err(|_| PkeyFailure::Badarg)
}

fn rsa_sign_pkcs1(
    digest: &str,
    hashed: &[u8],
    key: rsa::RsaPrivateKey,
) -> Result<Vec<u8>, PkeyFailure> {
    use rsa::signature::SignatureEncoding;
    use rsa::signature::hazmat::PrehashSigner;
    macro_rules! sign {
        ($digest:ty) => {{
            rsa::pkcs1v15::SigningKey::<$digest>::new(key)
                .sign_prehash(hashed)
                .map(|signature: rsa::pkcs1v15::Signature| signature.to_bytes().to_vec())
                .map_err(|_| PkeyFailure::Badarg)
        }};
    }
    match digest {
        "none" => key
            .sign(rsa::pkcs1v15::Pkcs1v15Sign::new_unprefixed(), hashed)
            .map_err(|_| PkeyFailure::Badarg),
        "sha" => sign!(sha1::Sha1),
        "sha256" => sign!(sha2::Sha256),
        "sha384" => sign!(sha2::Sha384),
        "sha512" => sign!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

fn rsa_verify_pkcs1(
    digest: &str,
    hashed: &[u8],
    signature: &[u8],
    key: rsa::RsaPublicKey,
) -> Result<bool, PkeyFailure> {
    use rsa::signature::hazmat::PrehashVerifier;
    macro_rules! verify {
        ($digest:ty) => {{
            let signature =
                rsa::pkcs1v15::Signature::try_from(signature).map_err(|_| PkeyFailure::Badarg)?;
            Ok(rsa::pkcs1v15::VerifyingKey::<$digest>::new(key)
                .verify_prehash(hashed, &signature)
                .is_ok())
        }};
    }
    match digest {
        "none" => Ok(key
            .verify(
                rsa::pkcs1v15::Pkcs1v15Sign::new_unprefixed(),
                hashed,
                signature,
            )
            .is_ok()),
        "sha" => verify!(sha1::Sha1),
        "sha256" => verify!(sha2::Sha256),
        "sha384" => verify!(sha2::Sha384),
        "sha512" => verify!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

fn eddsa_sign(message: &[u8], curve: &str, private: &[u8]) -> Result<Vec<u8>, PkeyFailure> {
    match curve {
        "ed25519" => {
            use ed25519_dalek::{Signer, SigningKey};
            let seed: [u8; 32] = private.try_into().map_err(|_| PkeyFailure::Badarg)?;
            Ok(SigningKey::from_bytes(&seed)
                .sign(message)
                .to_bytes()
                .to_vec())
        }
        "ed448" => crate::backend::ed448_sign(message, private).map_err(backend_failure),
        _ => Err(PkeyFailure::Badarg),
    }
}

fn eddsa_verify(
    message: &[u8],
    signature: &[u8],
    curve: &str,
    public: &[u8],
) -> Result<bool, PkeyFailure> {
    match curve {
        "ed25519" => {
            use ed25519_dalek::{Signature, Verifier, VerifyingKey};
            let public: [u8; 32] = public.try_into().map_err(|_| PkeyFailure::Badarg)?;
            let key = VerifyingKey::from_bytes(&public).map_err(|_| PkeyFailure::Badarg)?;
            let Ok(signature) = Signature::try_from(signature) else {
                return Ok(false);
            };
            Ok(key.verify(message, &signature).is_ok())
        }
        "ed448" => {
            crate::backend::ed448_verify(message, signature, public).map_err(backend_failure)
        }
        _ => Err(PkeyFailure::Badarg),
    }
}

fn pad_scalar(bytes: &[u8], width: usize) -> Result<Vec<u8>, PkeyFailure> {
    let significant = &bytes[bytes
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(bytes.len())..];
    if significant.len() > width {
        return Err(PkeyFailure::Badarg);
    }
    let mut padded = vec![0; width - significant.len()];
    padded.extend_from_slice(significant);
    Ok(padded)
}

fn ecdsa_prehash(hashed: &[u8], width: usize) -> Vec<u8> {
    if width != 66 || hashed.len() >= width {
        return hashed.to_vec();
    }
    let mut padded = vec![0; width - hashed.len()];
    padded.extend_from_slice(hashed);
    padded
}

fn ecdsa_sign(curve: &str, hashed: &[u8], private: &[u8]) -> Result<Vec<u8>, PkeyFailure> {
    macro_rules! sign {
        ($module:ident, $width:expr) => {{
            use $module::ecdsa::signature::hazmat::PrehashSigner;
            let scalar = pad_scalar(private, $width)?;
            let key = $module::ecdsa::SigningKey::from_bytes(scalar.as_slice().into())
                .map_err(|_| PkeyFailure::Badarg)?;
            let prehash = ecdsa_prehash(hashed, $width);
            let signature: $module::ecdsa::Signature = key
                .sign_prehash(&prehash)
                .map_err(|_| PkeyFailure::Badarg)?;
            Ok(signature.to_der().as_bytes().to_vec())
        }};
    }
    match curve {
        "secp256r1" | "prime256v1" => sign!(p256, 32),
        "secp384r1" => sign!(p384, 48),
        "secp521r1" => sign!(p521, 66),
        "secp256k1" => sign!(k256, 32),
        _ => crate::backend::ecdsa_sign(curve, hashed, private)
            .map_err(backend_failure)?
            .ok_or(PkeyFailure::Notsup),
    }
}

fn ecdsa_verify(
    curve: &str,
    hashed: &[u8],
    signature: &[u8],
    public: &[u8],
) -> Result<bool, PkeyFailure> {
    macro_rules! verify {
        ($module:ident, $width:expr) => {{
            use $module::ecdsa::signature::hazmat::PrehashVerifier;
            let key = $module::ecdsa::VerifyingKey::from_sec1_bytes(public)
                .map_err(|_| PkeyFailure::Badarg)?;
            let Ok(signature) = $module::ecdsa::Signature::from_der(signature) else {
                return Ok(false);
            };
            let prehash = ecdsa_prehash(hashed, $width);
            Ok(key.verify_prehash(&prehash, &signature).is_ok())
        }};
    }
    match curve {
        "secp256r1" | "prime256v1" => verify!(p256, 32),
        "secp384r1" => verify!(p384, 48),
        "secp521r1" => verify!(p521, 66),
        "secp256k1" => verify!(k256, 32),
        _ => crate::backend::ecdsa_verify(curve, hashed, signature, public)
            .map_err(backend_failure)?
            .ok_or(PkeyFailure::Notsup),
    }
}

#[derive(Clone, Debug)]
enum RsaPadding {
    Pkcs1,
    Pss {
        salt_len: Option<usize>,
        mgf1_digest: Option<String>,
    },
    X931,
}

#[derive(Clone, Debug)]
struct RsaOptions {
    padding: RsaPadding,
}

fn read_options(
    args: BifArgs<'_>,
    index: usize,
    algorithm: &str,
    digest: &str,
    for_verify: bool,
) -> Result<RsaOptions, PkeyFailure> {
    use num_traits::ToPrimitive;
    let result = args.with_term_ref(index, |root| {
        let mut padding = String::from("rsa_pkcs1_padding");
        let mut salt = None;
        let mut mgf1_digest = None;
        let mut failure = None;
        let visit = root.visit_list(usize::MAX, |item| {
            let TermRefListItem::Element(value) = item else {
                failure = Some(PkeyFailure::Badarg);
                return false;
            };
            if algorithm != "rsa" {
                failure = Some(PkeyFailure::Badarg);
                return false;
            }
            let read = (|| {
                if value.tuple_arity().map_err(projection_failure)? != Some(2) {
                    return Err(PkeyFailure::Badarg);
                }
                let name = value
                    .with_tuple_element(0, |name| name.as_atom())
                    .map_err(projection_failure)?
                    .ok_or(PkeyFailure::Badarg)?
                    .map_err(projection_failure)?
                    .ok_or(PkeyFailure::Badarg)?;
                let name = name.as_str();
                match name {
                    "rsa_padding" => {
                        padding = value
                            .with_tuple_element(1, |option| option.as_atom())
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?
                            .as_str()
                            .to_owned();
                    }
                    "rsa_mgf1_md" => {
                        let name = value
                            .with_tuple_element(1, |option| option.as_atom())
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?;
                        if digest_len(name.as_str()).is_none() {
                            return Err(PkeyFailure::BadDigestType(index as i64));
                        }
                        mgf1_digest = Some(name.as_str().to_owned());
                    }
                    "rsa_pss_saltlen" => {
                        let value = value
                            .with_tuple_element(1, |option| option.as_number())
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?
                            .map_err(projection_failure)?
                            .ok_or(PkeyFailure::Badarg)?;
                        let dreamvm_bif_traits::TermNumber::Integer(value) = value else {
                            return Err(PkeyFailure::Badarg);
                        };
                        // OTP reads this option with enif_get_int (C int).
                        let value = value.to_i32().ok_or(PkeyFailure::Badarg)?;
                        if value < -2 {
                            return Err(PkeyFailure::Badarg);
                        }
                        salt = Some(value);
                    }
                    _ => return Err(PkeyFailure::Badarg),
                }
                Ok(())
            })();
            if let Err(error) = read {
                failure = Some(error);
                false
            } else {
                true
            }
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { .. }) => {}
            Ok(_) => return Err(PkeyFailure::Badarg),
            Err(error) => return Err(projection_failure(error)),
        }
        if algorithm != "rsa" {
            return Ok(RsaOptions {
                padding: RsaPadding::Pkcs1,
            });
        }
        let padding = match padding.as_str() {
            "rsa_pkcs1_padding" => RsaPadding::Pkcs1,
            "rsa_x931_padding" => RsaPadding::X931,
            "rsa_pkcs1_pss_padding" => {
                let size = digest_len(digest).ok_or(PkeyFailure::Badarg)?;
                let salt_len = match salt {
                    None | Some(-1) => Some(size),
                    Some(-2) if !for_verify => Some(size),
                    Some(-2) => None,
                    Some(value) => Some(value as usize),
                };
                RsaPadding::Pss {
                    salt_len,
                    mgf1_digest,
                }
            }
            _ => return Err(PkeyFailure::Badarg),
        };
        Ok(RsaOptions { padding })
    });
    result.map_err(access_failure)?
}

fn rsa_sign_pss(
    digest: &str,
    hashed: &[u8],
    key: rsa::RsaPrivateKey,
    salt_len: usize,
) -> Result<Vec<u8>, PkeyFailure> {
    use rsa::signature::SignatureEncoding;
    use rsa::signature::hazmat::RandomizedPrehashSigner;
    macro_rules! sign {
        ($digest:ty) => {{
            rsa::pss::SigningKey::<$digest>::new_with_salt_len(key, salt_len)
                .sign_prehash_with_rng(&mut rand::rngs::OsRng, hashed)
                .map(|signature: rsa::pss::Signature| signature.to_bytes().to_vec())
                .map_err(|_| PkeyFailure::Badarg)
        }};
    }
    match digest {
        "sha" => sign!(sha1::Sha1),
        "sha256" => sign!(sha2::Sha256),
        "sha384" => sign!(sha2::Sha384),
        "sha512" => sign!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

fn rsa_verify_pss(
    digest: &str,
    hashed: &[u8],
    signature: &[u8],
    key: rsa::RsaPublicKey,
    salt_len: usize,
) -> Result<bool, PkeyFailure> {
    use rsa::signature::hazmat::PrehashVerifier;
    let signature = rsa::pss::Signature::try_from(signature).map_err(|_| PkeyFailure::Badarg)?;
    macro_rules! verify {
        ($digest:ty) => {{
            Ok(
                rsa::pss::VerifyingKey::<$digest>::new_with_salt_len(key, salt_len)
                    .verify_prehash(hashed, &signature)
                    .is_ok(),
            )
        }};
    }
    match digest {
        "sha" => verify!(sha1::Sha1),
        "sha256" => verify!(sha2::Sha256),
        "sha384" => verify!(sha2::Sha384),
        "sha512" => verify!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

fn hash_digest(name: &str, bytes: &[u8]) -> Result<Vec<u8>, PkeyFailure> {
    resolve_input(
        "mldsa44",
        name,
        SignInput {
            bytes: bytes.to_vec(),
            prehashed: false,
        },
    )
}

fn mgf1(name: &str, seed: &[u8], wanted: usize) -> Result<Vec<u8>, PkeyFailure> {
    let mut output = Vec::new();
    output
        .try_reserve(wanted)
        .map_err(|_| PkeyFailure::Allocation)?;
    let mut counter = 0_u32;
    while output.len() < wanted {
        let mut block = Vec::with_capacity(seed.len() + 4);
        block.extend_from_slice(seed);
        block.extend_from_slice(&counter.to_be_bytes());
        output.extend_from_slice(&hash_digest(name, &block)?);
        counter = counter.checked_add(1).ok_or(PkeyFailure::Badarg)?;
    }
    output.truncate(wanted);
    Ok(output)
}

fn rsa_sign_pss_custom(
    digest: &str,
    mgf_digest: &str,
    hashed: &[u8],
    key: &rsa::RsaPrivateKey,
    salt_len: usize,
) -> Result<Vec<u8>, PkeyFailure> {
    use rand::RngCore;
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};
    let n = key.n();
    let em_bits = n.bits() - 1;
    let em_len = em_bits.div_ceil(8);
    let h_len = digest_len(digest).ok_or(PkeyFailure::Badarg)?;
    if h_len
        .checked_add(salt_len)
        .and_then(|needed| needed.checked_add(2))
        .is_none_or(|needed| needed > em_len)
    {
        return Err(PkeyFailure::Badarg);
    }
    let mut salt = vec![0; salt_len];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut m_prime = Vec::with_capacity(8 + hashed.len() + salt.len());
    m_prime.extend_from_slice(&[0; 8]);
    m_prime.extend_from_slice(hashed);
    m_prime.extend_from_slice(&salt);
    let h = hash_digest(digest, &m_prime)?;
    let ps_len = em_len - salt_len - h_len - 2;
    let mut db = vec![0; ps_len];
    db.push(1);
    db.extend_from_slice(&salt);
    let mask = mgf1(mgf_digest, &h, db.len())?;
    for (byte, mask) in db.iter_mut().zip(mask) {
        *byte ^= mask;
    }
    let top_bits = (8 * em_len - em_bits) as u32;
    if top_bits > 0 {
        db[0] &= 0xff >> top_bits;
    }
    db.extend_from_slice(&h);
    db.push(0xbc);
    let value = rsa::BigUint::from_bytes_be(&db);
    if &value >= n {
        return Err(PkeyFailure::Badarg);
    }
    let signature = value.modpow(key.d(), n).to_bytes_be();
    let mut output = vec![0; key.size()];
    if signature.len() > output.len() {
        return Err(PkeyFailure::Badarg);
    }
    let offset = output.len() - signature.len();
    output[offset..].copy_from_slice(&signature);
    Ok(output)
}

fn rsa_verify_pss_custom(
    digest: &str,
    mgf_digest: &str,
    hashed: &[u8],
    signature: &[u8],
    key: &rsa::RsaPublicKey,
    salt_len: Option<usize>,
) -> Result<bool, PkeyFailure> {
    use rsa::traits::PublicKeyParts;
    let n = key.n();
    let em_bits = n.bits() - 1;
    let em_len = em_bits.div_ceil(8);
    let h_len = digest_len(digest).ok_or(PkeyFailure::Badarg)?;
    if signature.len() != key.size() {
        return Ok(false);
    }
    let value = rsa::BigUint::from_bytes_be(signature);
    if &value >= n {
        return Ok(false);
    }
    let encoded = value.modpow(key.e(), n).to_bytes_be();
    if encoded.len() > em_len || em_len < h_len + 2 {
        return Ok(false);
    }
    let mut em = vec![0; em_len];
    em[em_len - encoded.len()..].copy_from_slice(&encoded);
    if em[em_len - 1] != 0xbc {
        return Ok(false);
    }
    let top_bits = (8 * em_len - em_bits) as u32;
    if top_bits > 0 && em[0] & (0xff << (8 - top_bits)) != 0 {
        return Ok(false);
    }
    let (masked_db, tail) = em.split_at(em_len - h_len - 1);
    let h = &tail[..h_len];
    let mask = mgf1(mgf_digest, h, masked_db.len())?;
    let mut db: Vec<u8> = masked_db.iter().zip(mask).map(|(a, b)| a ^ b).collect();
    if top_bits > 0 {
        db[0] &= 0xff >> top_bits;
    }
    let Some(separator) = db.iter().position(|byte| *byte != 0) else {
        return Ok(false);
    };
    if db[separator] != 1 {
        return Ok(false);
    }
    let salt = &db[separator + 1..];
    if salt_len.is_some_and(|wanted| wanted != salt.len()) {
        return Ok(false);
    }
    let mut m_prime = Vec::with_capacity(8 + hashed.len() + salt.len());
    m_prime.extend_from_slice(&[0; 8]);
    m_prime.extend_from_slice(hashed);
    m_prime.extend_from_slice(salt);
    Ok(hash_digest(digest, &m_prime)? == h)
}

fn mldsa_failure(failure: crate::mldsa::MldsaFailure) -> PkeyFailure {
    match failure {
        crate::mldsa::MldsaFailure::InvalidKey => PkeyFailure::Badarg,
        crate::mldsa::MldsaFailure::Sign => PkeyFailure::Provider,
    }
}

fn check_algorithm(algorithm: &str) -> Result<(), PkeyFailure> {
    if matches!(algorithm, "rsa" | "ecdsa" | "dss" | "eddsa")
        || crate::mldsa::Variant::from_atom(algorithm).is_some()
    {
        Ok(())
    } else {
        Err(PkeyFailure::UnknownAlgorithm)
    }
}

fn sign_leaf(args: BifArgs<'_>) -> Result<Vec<u8>, PkeyFailure> {
    let algorithm = atom_at(args, 0)?;
    let digest = atom_at(args, 1)?;
    check_digest(&algorithm, &digest)?;
    let source = read_input(args, 2)?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        // The OpenSSL DSA adapter owns its digest context for plaintext and
        // consumes prehashed bytes unchanged for OTP's {digest, Data} form.
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_options(args, 4, &algorithm, &digest, false)?;
    check_algorithm(&algorithm)?;
    match algorithm.as_str() {
        "rsa" => {
            let key = read_rsa_private(args, 3)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_sign_pkcs1(&digest, &input, key),
                RsaPadding::Pss {
                    salt_len: Some(salt_len),
                    mgf1_digest,
                } => match mgf1_digest {
                    None => rsa_sign_pss(&digest, &input, key, salt_len),
                    Some(mgf) if mgf == digest => rsa_sign_pss(&digest, &input, key, salt_len),
                    Some(mgf) => rsa_sign_pss_custom(&digest, &mgf, &input, &key, salt_len),
                },
                RsaPadding::Pss { salt_len: None, .. } => Err(PkeyFailure::Notsup),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPrivateKey;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_sign(&digest, &input, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, private) = read_ec_key(args, 3)?;
            ecdsa_sign(&curve, &input, &private)
        }
        "eddsa" => {
            let (curve, private) = read_eddsa_key(args, 3)?;
            eddsa_sign(&input, &curve, &private)
        }
        "dss" => {
            let components = read_binary_list(args, 3, 4)?;
            if components.len() != 4 {
                return Err(PkeyFailure::Badarg);
            }
            crate::backend::dss_sign(
                &digest,
                &input,
                prehashed,
                &components[0],
                &components[1],
                &components[2],
                &components[3],
            )
            .map_err(backend_failure)
        }
        _ => {
            let variant =
                crate::mldsa::Variant::from_atom(&algorithm).ok_or(PkeyFailure::Badarg)?;
            let (encoding, private) = read_mldsa_private(args, 3)?;
            crate::mldsa::sign(variant, &input, &private, encoding).map_err(mldsa_failure)
        }
    }
}

fn verify_leaf(args: BifArgs<'_>) -> Result<bool, PkeyFailure> {
    let algorithm = atom_at(args, 0)?;
    let digest = atom_at(args, 1)?;
    check_digest(&algorithm, &digest)?;
    let source = read_input(args, 2)?;
    let prehashed = source.prehashed;
    let input = if algorithm == "dss" {
        check_prehashed_size(&digest, &source)?;
        source.bytes
    } else {
        resolve_input(&algorithm, &digest, source)?
    };
    let options = read_options(args, 5, &algorithm, &digest, true)?;
    // pkey.c validates options before inspecting the signature binary.
    let signature = binary_at(args, 3)?;
    check_algorithm(&algorithm)?;
    match algorithm.as_str() {
        "rsa" => {
            let key = read_rsa_public(args, 4)?;
            match options.padding {
                RsaPadding::Pkcs1 => rsa_verify_pkcs1(&digest, &input, &signature, key),
                RsaPadding::Pss {
                    salt_len: Some(salt_len),
                    mgf1_digest,
                } => match mgf1_digest {
                    None => rsa_verify_pss(&digest, &input, &signature, key, salt_len),
                    Some(mgf) if mgf == digest => {
                        rsa_verify_pss(&digest, &input, &signature, key, salt_len)
                    }
                    Some(mgf) => rsa_verify_pss_custom(
                        &digest,
                        &mgf,
                        &input,
                        &signature,
                        &key,
                        Some(salt_len),
                    ),
                },
                RsaPadding::Pss {
                    salt_len: None,
                    mgf1_digest,
                } => rsa_verify_pss_custom(
                    &digest,
                    mgf1_digest.as_deref().unwrap_or(&digest),
                    &input,
                    &signature,
                    &key,
                    None,
                ),
                RsaPadding::X931 => {
                    use rsa::pkcs1::EncodeRsaPublicKey;
                    let der = key.to_pkcs1_der().map_err(|_| PkeyFailure::Badarg)?;
                    crate::backend::rsa_x931_verify(&digest, &input, &signature, der.as_bytes())
                        .map_err(backend_failure)
                }
            }
        }
        "ecdsa" => {
            let (curve, public) = read_ec_key(args, 4)?;
            ecdsa_verify(&curve, &input, &signature, &public)
        }
        "eddsa" => {
            let (curve, public) = read_eddsa_key(args, 4)?;
            eddsa_verify(&input, &signature, &curve, &public)
        }
        "dss" => {
            let components = read_binary_list(args, 4, 4)?;
            if components.len() != 4 {
                return Err(PkeyFailure::Badarg);
            }
            crate::backend::dss_verify(
                &digest,
                &input,
                prehashed,
                &signature,
                &components[0],
                &components[1],
                &components[2],
                &components[3],
            )
            .map_err(backend_failure)
        }
        _ => {
            let variant =
                crate::mldsa::Variant::from_atom(&algorithm).ok_or(PkeyFailure::Badarg)?;
            let public = binary_at(args, 4)?;
            crate::mldsa::verify(variant, &input, &signature, &public).map_err(mldsa_failure)
        }
    }
}

/// Ordinary private NIF called by OTP's `crypto:sign/5` BEAM wrapper.
/// `pkey_sign_heavy_nif/5` belongs to the separate SLH-DSA path.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "pkey_sign_nif",
    arity = 5,
    cost = 100,
    visibility = "private_nif"
)]
pub fn bif_pkey_sign_nif_5_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match sign_leaf(args) {
        Ok(signature) => match call.return_binary(args, signature) {
            Ok(outcome) => outcome,
            Err(error) => raise(call, build_failure(error)),
        },
        Err(failure) => raise(call, failure),
    }
}

/// Ordinary private NIF called by OTP's `crypto:verify/6` BEAM wrapper.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "pkey_verify_nif",
    arity = 6,
    cost = 80,
    visibility = "private_nif"
)]
pub fn bif_pkey_verify_nif_6_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    match verify_leaf(args) {
        Ok(verified) => match call.return_bool(args, verified) {
            Ok(outcome) => outcome,
            Err(error) => raise(call, build_failure(error)),
        },
        Err(failure) => raise(call, failure),
    }
}

#[cfg(test)]
#[path = "pkey_selected_kat.rs"]
mod kat_vectors;
