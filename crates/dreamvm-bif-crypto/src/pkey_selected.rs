//! Lexical owner of OTP's shared private pkey sign and verify NIFs.
//!
//! The public sign/verify arities remain in crypto.beam. This module admits
//! their normalized arguments as typed resident projections before dispatching
//! the RSA, DSS, ECDSA, EdDSA, or ML-DSA operation.

#[derive(Clone, Copy, Debug)]
pub(crate) enum PkeyFailure {
    Badarg,
    BadDigestType(i64),
    BadDigestList,
    ExpectedDigestHead,
    BadDigestElement,
    BadDigestSize,
    UnknownAlgorithm,
    Notsup,
    Provider,
    /// A structured `crypto.c` NIF error: `{error, {"pkey.c", Line}, Message}`.
    Nif {
        line: i64,
        message: &'static str,
    },
    Allocation,
}

impl PkeyFailure {
    /// `EVP_PKEY_sign` refused the input, or failed while signing.
    pub(crate) const SIGN: Self = Self::Nif {
        line: 884,
        message: "Can't EVP_PKEY_sign",
    };
    /// The signature digest and the RSA padding cannot be used together.
    const SIGN_PADDING: Self = Self::Nif {
        line: 854,
        message: "Can't EVP_PKEY_CTX_set_rsa_padding",
    };
    const VERIFY_PADDING: Self = Self::Nif {
        line: 1088,
        message: "Can't EVP_PKEY_CTX_set_rsa_padding",
    };
}

pub(crate) fn backend_failure(error: crate::backend::BackendFailure) -> PkeyFailure {
    match error {
        #[cfg(feature = "c-openssl")]
        crate::backend::BackendFailure::Badarg => PkeyFailure::Badarg,
        crate::backend::BackendFailure::Notsup => PkeyFailure::Notsup,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct SignInput {
    pub(crate) bytes: Vec<u8>,
    pub(crate) prehashed: bool,
}

pub(crate) fn digest_len(name: &str) -> Option<usize> {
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

pub(crate) fn check_digest(algorithm: &str, digest: &str) -> Result<(), PkeyFailure> {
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

pub(crate) fn check_prehashed_size(digest: &str, input: &SignInput) -> Result<(), PkeyFailure> {
    if input.prehashed && digest != "none" {
        let expected = digest_len(digest).ok_or(PkeyFailure::BadDigestType(1))?;
        if input.bytes.len() != expected {
            return Err(PkeyFailure::BadDigestSize);
        }
    }
    Ok(())
}

pub(crate) fn resolve_input(
    algorithm: &str,
    digest: &str,
    input: SignInput,
) -> Result<Vec<u8>, PkeyFailure> {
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

/// `[E, N, D]` or `[E, N, D, P, Q | _]`. Without primes the `rsa` crate
/// recovers them with big-integer arithmetic that panics on a zero `N` or `D`,
/// so those are rejected here with the errors OpenSSL raises (a zero `D` is
/// checked first, as `crypto:sign(rsa, _, _, [65537, 0, 0])` shows).
pub(crate) fn rsa_private_from_parts(parts: &[Vec<u8>]) -> Result<rsa::RsaPrivateKey, PkeyFailure> {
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
        if d.bits() == 0 {
            return Err(PkeyFailure::Provider);
        }
        if n.bits() == 0 {
            return Err(PkeyFailure::Badarg);
        }
        Vec::new()
    };
    rsa::RsaPrivateKey::from_components(n, e, d, primes).map_err(|_| PkeyFailure::Badarg)
}

pub(crate) fn rsa_sign_pkcs1(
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
        "sha224" => sign!(sha2::Sha224),
        "sha256" => sign!(sha2::Sha256),
        "sha384" => sign!(sha2::Sha384),
        "sha512" => sign!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

pub(crate) fn rsa_verify_pkcs1(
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
        "sha224" => verify!(sha2::Sha224),
        "sha256" => verify!(sha2::Sha256),
        "sha384" => verify!(sha2::Sha384),
        "sha512" => verify!(sha2::Sha512),
        _ => Err(PkeyFailure::Notsup),
    }
}

pub(crate) fn eddsa_sign(
    message: &[u8],
    curve: &str,
    private: &[u8],
) -> Result<Vec<u8>, PkeyFailure> {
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

pub(crate) fn eddsa_verify(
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

pub(crate) fn ecdsa_sign(
    curve: &str,
    hashed: &[u8],
    private: &[u8],
) -> Result<Vec<u8>, PkeyFailure> {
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

pub(crate) fn ecdsa_verify(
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

/// `rsa_pss_saltlen`, kept as OTP hands it to the provider: omitted and `-2`
/// leave the length unset, which is not the same as an explicit `-1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PssSalt {
    /// The provider's default: the digest length, or the most the modulus
    /// leaves room for when signing, and whatever the signature carries when
    /// verifying.
    Unset,
    /// `-1`: the digest length.
    Digest,
    Explicit(usize),
}

impl PssSalt {
    /// The salt length a verifier must find, or `None` to accept any.
    pub(crate) fn expected(self, digest: &str) -> Option<usize> {
        match self {
            Self::Unset => None,
            Self::Digest => digest_len(digest),
            Self::Explicit(len) => Some(len),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RsaPadding {
    Pkcs1,
    Pss {
        salt: PssSalt,
        mgf1_digest: Option<String>,
    },
    X931,
    /// `rsa_no_padding`: the raw RSA operation over a modulus-sized message.
    None,
}

#[derive(Clone, Debug)]
pub(crate) struct RsaOptions {
    pub(crate) padding: RsaPadding,
}

/// The RSA private-key operation behind raw and PSS signing: blinded, and
/// checked against the public key so a faulty CRT result is never released.
/// Entropy exhaustion and a failed check are both OTP's `EVP_PKEY_sign` error.
fn rsa_private_op(
    key: &rsa::RsaPrivateKey,
    value: &rsa::BigUint,
) -> Result<rsa::BigUint, PkeyFailure> {
    rsa_private_op_with(rand::rngs::OsRng, key, value)
}

fn rsa_private_op_with<R: rand::RngCore>(
    mut entropy: R,
    key: &rsa::RsaPrivateKey,
    value: &rsa::BigUint,
) -> Result<rsa::BigUint, PkeyFailure> {
    use rand::SeedableRng as _;
    // Blinding draws a variable amount through the infallible `Rng` interface,
    // which panics when the system has no entropy. Take the whole seed through
    // the fallible one first, so a failure is reported before any private-key
    // work and the blinding factor is never drawn from a stand-in.
    let mut seed = <rand::rngs::StdRng as rand::SeedableRng>::Seed::default();
    entropy
        .try_fill_bytes(&mut seed)
        .map_err(|_| PkeyFailure::SIGN)?;
    let mut blinding = rand::rngs::StdRng::from_seed(seed);
    rsa::hazmat::rsa_decrypt_and_check(key, Some(&mut blinding), value)
        .map_err(|_| PkeyFailure::SIGN)
}

/// `rsa_no_padding` signing. OpenSSL accepts it only without a signature
/// digest and for a message exactly the modulus size, below the modulus; both
/// are checked before the message becomes a big integer.
pub(crate) fn rsa_sign_unpadded(
    digest: &str,
    message: &[u8],
    key: &rsa::RsaPrivateKey,
) -> Result<Vec<u8>, PkeyFailure> {
    use rsa::traits::PublicKeyParts;
    if digest != "none" {
        return Err(PkeyFailure::SIGN_PADDING);
    }
    if message.len() != key.size() {
        return Err(PkeyFailure::SIGN);
    }
    let value = rsa::BigUint::from_bytes_be(message);
    if &value >= key.n() {
        return Err(PkeyFailure::SIGN);
    }
    pad_scalar(&rsa_private_op(key, &value)?.to_bytes_be(), key.size())
}

/// `rsa_no_padding` verification: the signature's public-key image must equal
/// the message. A digest is refused as for signing. OpenSSL left-pads a
/// signature shorter than the modulus, as when its leading zero bytes were
/// dropped, so only an empty, over-long or out-of-range signature, or a
/// message of the wrong size, fails verification.
pub(crate) fn rsa_verify_unpadded(
    digest: &str,
    message: &[u8],
    signature: &[u8],
    key: &rsa::RsaPublicKey,
) -> Result<bool, PkeyFailure> {
    use rsa::traits::PublicKeyParts;
    if digest != "none" {
        return Err(PkeyFailure::VERIFY_PADDING);
    }
    if signature.is_empty() || signature.len() > key.size() || message.len() != key.size() {
        return Ok(false);
    }
    let value = rsa::BigUint::from_bytes_be(signature);
    if &value >= key.n() {
        return Ok(false);
    }
    let image = pad_scalar(&value.modpow(key.e(), key.n()).to_bytes_be(), key.size())?;
    Ok(image == message)
}

pub(crate) fn rsa_verify_pss(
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
        "sha224" => verify!(sha2::Sha224),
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
        .try_reserve_exact(wanted)
        .map_err(|_| PkeyFailure::Allocation)?;
    mgf1_append(&mut output, name, seed, wanted)?;
    Ok(output)
}

/// Appends mask bytes until `output` holds `wanted`. It takes only what is
/// still wanted from the last digest, so a reservation of `wanted` covers
/// every append.
fn mgf1_append(
    output: &mut Vec<u8>,
    name: &str,
    seed: &[u8],
    wanted: usize,
) -> Result<(), PkeyFailure> {
    let mut counter = 0_u32;
    while output.len() < wanted {
        let mut block = Vec::with_capacity(seed.len() + 4);
        block.extend_from_slice(seed);
        block.extend_from_slice(&counter.to_be_bytes());
        let digest = hash_digest(name, &block)?;
        let take = digest.len().min(wanted - output.len());
        output.extend_from_slice(&digest[..take]);
        counter = counter.checked_add(1).ok_or(PkeyFailure::Badarg)?;
    }
    Ok(())
}

fn fill_pss_salt(dst: &mut [u8], rng: &mut impl rand::RngCore) -> Result<(), PkeyFailure> {
    rng.try_fill_bytes(dst).map_err(|_| PkeyFailure::SIGN)
}

/// RSASSA-PSS signing of a digest, with `mgf_digest` for MGF1 (the signing
/// digest when `None`).
///
/// An unset salt length is the digest length, or less when the modulus has no
/// room for it (`min(hLen, emLen - hLen - 2)`, as OpenSSL's provider default).
/// An explicit length is checked against the modulus before any salt is
/// allocated or drawn.
pub(crate) fn rsa_sign_pss(
    digest: &str,
    mgf_digest: Option<&str>,
    hashed: &[u8],
    key: &rsa::RsaPrivateKey,
    salt: PssSalt,
) -> Result<Vec<u8>, PkeyFailure> {
    use rsa::traits::PublicKeyParts;
    let n = key.n();
    let em_bits = n.bits() - 1;
    let em_len = em_bits.div_ceil(8);
    let h_len = digest_len(digest).ok_or(PkeyFailure::SIGN)?;
    let room = em_len.checked_sub(h_len + 2).ok_or(PkeyFailure::SIGN)?;
    let salt_len = match salt {
        PssSalt::Unset => h_len.min(room),
        PssSalt::Digest => h_len,
        PssSalt::Explicit(len) => len,
    };
    if salt_len > room {
        return Err(PkeyFailure::SIGN);
    }
    let mut salt = vec![0; salt_len];
    fill_pss_salt(&mut salt, &mut rand::rngs::OsRng)?;
    let mut m_prime = Vec::with_capacity(8 + hashed.len() + salt.len());
    m_prime.extend_from_slice(&[0; 8]);
    m_prime.extend_from_slice(hashed);
    m_prime.extend_from_slice(&salt);
    let h = hash_digest(digest, &m_prime)?;
    let mut db = vec![0; room - salt_len];
    db.push(1);
    db.extend_from_slice(&salt);
    let mask = mgf1(mgf_digest.unwrap_or(digest), &h, db.len())?;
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
        return Err(PkeyFailure::SIGN);
    }
    pad_scalar(&rsa_private_op(key, &value)?.to_bytes_be(), key.size())
}

pub(crate) fn rsa_verify_pss_custom(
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

pub(crate) fn mldsa_failure(failure: crate::mldsa::MldsaFailure) -> PkeyFailure {
    match failure {
        crate::mldsa::MldsaFailure::InvalidKey => PkeyFailure::Nif {
            line: 649,
            message: "Can't create PKEY fromdata",
        },
        crate::mldsa::MldsaFailure::Sign => PkeyFailure::Provider,
    }
}

pub(crate) fn check_algorithm(algorithm: &str) -> Result<(), PkeyFailure> {
    if matches!(algorithm, "rsa" | "ecdsa" | "dss" | "eddsa")
        || crate::mldsa::Variant::from_atom(algorithm).is_some()
    {
        Ok(())
    } else {
        Err(PkeyFailure::UnknownAlgorithm)
    }
}

#[cfg(test)]
#[path = "pkey_selected_kat.rs"]
mod kat_vectors;

#[cfg(test)]
mod rsa_private_key_tests {
    use super::*;

    fn parts(values: &[&[u8]]) -> Vec<Vec<u8>> {
        values.iter().map(|v| v.to_vec()).collect()
    }

    #[test]
    fn three_part_key_with_zero_private_exponent_is_a_provider_error() {
        let key = parts(&[&[1, 0, 1], &[0x0c, 0xa1], &[]]);
        assert!(matches!(
            rsa_private_from_parts(&key),
            Err(PkeyFailure::Provider)
        ));
    }

    #[test]
    fn zero_private_exponent_wins_over_zero_modulus() {
        let key = parts(&[&[1, 0, 1], &[], &[]]);
        assert!(matches!(
            rsa_private_from_parts(&key),
            Err(PkeyFailure::Provider)
        ));
    }

    #[test]
    fn three_part_key_with_zero_modulus_is_badarg() {
        let key = parts(&[&[1, 0, 1], &[], &[1]]);
        assert!(matches!(
            rsa_private_from_parts(&key),
            Err(PkeyFailure::Badarg)
        ));
    }

    /// The reservation covers every append: the buffer never regrows, and the
    /// bytes are the same MGF1 stream whatever length is asked for.
    #[test]
    fn mgf1_appends_only_within_its_reservation() {
        assert_eq!(mgf1("sha", b"foo", 3).unwrap(), [0x1a, 0xc9, 0x07]);
        let long = mgf1("sha256", b"seed", 70).unwrap();
        for wanted in [0, 1, 31, 32, 33, 50, 64, 70] {
            let mut mask = Vec::new();
            mask.try_reserve_exact(wanted).unwrap();
            let reserved = mask.capacity();
            mgf1_append(&mut mask, "sha256", b"seed", wanted).unwrap();
            assert_eq!(mask, long[..wanted]);
            assert_eq!(mask.capacity(), reserved, "{wanted}");
            assert_eq!(mgf1("sha256", b"seed", wanted).unwrap(), long[..wanted]);
        }
    }

    #[test]
    fn pss_custom_salt_uses_fallible_rng() {
        struct FailingRng;
        impl rand::RngCore for FailingRng {
            fn next_u32(&mut self) -> u32 {
                panic!("must not call panicking RNG methods")
            }
            fn next_u64(&mut self) -> u64 {
                panic!("must not call panicking RNG methods")
            }
            fn fill_bytes(&mut self, _dest: &mut [u8]) {
                panic!("must not call panicking fill_bytes")
            }
            fn try_fill_bytes(&mut self, _dest: &mut [u8]) -> Result<(), rand::Error> {
                Err(rand::Error::from(
                    std::num::NonZeroU32::new(1).expect("non-zero error code"),
                ))
            }
        }

        let mut salt = [0_u8; 32];
        assert!(matches!(
            fill_pss_salt(&mut salt, &mut FailingRng),
            Err(PkeyFailure::Nif { line: 884, .. })
        ));
    }

    /// An RNG that cannot supply entropy and panics if asked the infallible way.
    struct NoEntropy;

    impl rand::RngCore for NoEntropy {
        fn next_u32(&mut self) -> u32 {
            panic!("must not call panicking next_u32")
        }
        fn next_u64(&mut self) -> u64 {
            panic!("must not call panicking next_u64")
        }
        fn fill_bytes(&mut self, _dest: &mut [u8]) {
            panic!("must not call panicking fill_bytes")
        }
        fn try_fill_bytes(&mut self, _dest: &mut [u8]) -> Result<(), rand::Error> {
            Err(rand::Error::from(
                std::num::NonZeroU32::new(1).expect("non-zero error code"),
            ))
        }
    }

    impl rand::CryptoRng for NoEntropy {}

    /// Losing entropy must come back as the signing error before any
    /// private-key work, not a panic or a signature made with a stand-in
    /// blinding factor.
    #[test]
    fn private_operation_reports_lost_entropy_without_panicking() {
        use rsa::traits::PublicKeyParts;
        let key = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap();
        let value = rsa::BigUint::from(0x1234_5678_u32);
        assert!(matches!(
            rsa_private_op_with(NoEntropy, &key, &value),
            Err(PkeyFailure::Nif { line: 884, .. })
        ));
        let signature = rsa_private_op(&key, &value).unwrap();
        assert_eq!(signature.modpow(key.e(), key.n()), value);
    }

    /// OpenSSL signs with `min(hLen, emLen - hLen - 2)` when the salt length
    /// is unset, so a 1024-bit key and SHA-512 leave 62 bytes where the
    /// explicit digest length (64) cannot fit. Salts that do not fit are
    /// refused before any is allocated.
    #[test]
    fn pss_unset_salt_shrinks_to_the_modulus_and_explicit_salt_must_fit() {
        let key = rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap();
        let public = key.to_public_key();
        let hashed = hash_digest("sha512", b"message").unwrap();

        let signature = rsa_sign_pss("sha512", None, &hashed, &key, PssSalt::Unset).unwrap();
        assert!(rsa_verify_pss("sha512", &hashed, &signature, public.clone(), 62).unwrap());
        assert!(!rsa_verify_pss("sha512", &hashed, &signature, public.clone(), 61).unwrap());
        let custom = rsa_sign_pss("sha512", Some("sha256"), &hashed, &key, PssSalt::Unset).unwrap();
        assert!(
            rsa_verify_pss_custom("sha512", "sha256", &hashed, &custom, &public, Some(62)).unwrap()
        );

        for salt in [
            PssSalt::Digest,
            PssSalt::Explicit(63),
            PssSalt::Explicit(i32::MAX as usize),
        ] {
            assert!(
                matches!(
                    rsa_sign_pss("sha512", None, &hashed, &key, salt),
                    Err(PkeyFailure::Nif { line: 884, .. })
                ),
                "{salt:?}"
            );
        }
        let fitting = rsa_sign_pss("sha512", None, &hashed, &key, PssSalt::Explicit(62)).unwrap();
        assert!(rsa_verify_pss("sha512", &hashed, &fitting, public, 62).unwrap());

        // SHA-224 signs and verifies like the other digests, with the default
        // salt, an explicit one, and PKCS#1 v1.5.
        let hashed = hash_digest("sha224", b"message").unwrap();
        let public = key.to_public_key();
        let signature = rsa_sign_pss("sha224", None, &hashed, &key, PssSalt::Unset).unwrap();
        assert!(rsa_verify_pss("sha224", &hashed, &signature, public.clone(), 28).unwrap());
        let explicit = rsa_sign_pss("sha224", None, &hashed, &key, PssSalt::Explicit(20)).unwrap();
        assert!(rsa_verify_pss("sha224", &hashed, &explicit, public.clone(), 20).unwrap());
        assert!(!rsa_verify_pss("sha224", &hashed, &explicit, public.clone(), 28).unwrap());
        let pkcs1 = rsa_sign_pkcs1("sha224", &hashed, key.clone()).unwrap();
        assert!(rsa_verify_pkcs1("sha224", &hashed, &pkcs1, public).unwrap());

        // A digest with room to spare keeps its own length.
        let short = hash_digest("sha256", b"message").unwrap();
        let signature = rsa_sign_pss("sha256", None, &short, &key, PssSalt::Unset).unwrap();
        assert!(rsa_verify_pss("sha256", &short, &signature, key.to_public_key(), 32).unwrap());
    }
}
