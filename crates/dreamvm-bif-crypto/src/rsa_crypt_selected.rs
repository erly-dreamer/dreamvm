//! Selected private `crypto:pkey_crypt_nif/6` RSA owner.
//!
//! OTP's four public RSA crypt functions remain in `crypto.beam`. They pass a
//! binary input, a key normalized by `format_pkey/2`, an option list, and two
//! flags here. The flags are true only for the literal atom `true`, as in
//! `lib/crypto/c_src/pkey.c:pkey_crypt_nif` on the pinned OTP.

use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
    NativeOutcome, RegionSetListVisit, TermRefListItem,
};
use dreamvm_term::{RegionSetTermBuildRejection, RegionSetTermProjectionRejection};

#[derive(Clone, Copy, Debug)]
enum CryptFailure {
    Nif {
        kind: &'static str,
        line: i64,
        argument: i64,
        message: &'static str,
    },
    Notsup,
    Allocation,
    Cancelled,
}

fn nif_badarg(line: i64, argument: i64, message: &'static str) -> CryptFailure {
    CryptFailure::Nif {
        kind: "badarg",
        line,
        argument,
        message,
    }
}

fn nif_error(line: i64, message: &'static str) -> CryptFailure {
    CryptFailure::Nif {
        kind: "error",
        line,
        argument: -1,
        message,
    }
}

fn exception(failure: CryptFailure) -> ExceptionSpec {
    match failure {
        CryptFailure::Nif {
            kind,
            line,
            argument,
            message,
        } => ExceptionSpec::CryptoNifError {
            file: "pkey.c",
            kind,
            line,
            argument,
            message,
        },
        CryptFailure::Notsup => ExceptionSpec::ErrorName("notsup"),
        CryptFailure::Allocation => ExceptionSpec::SystemLimit,
        CryptFailure::Cancelled => ExceptionSpec::RustPanic,
    }
}

fn raise<'call>(call: &mut NativeCall<'call>, failure: CryptFailure) -> NativeOutcome<'call> {
    call.raise(exception(failure))
        .expect("rejected RSA crypt NIF retains its exception terminal")
}

fn projection_failure(error: RegionSetTermProjectionRejection) -> CryptFailure {
    match error {
        RegionSetTermProjectionRejection::Allocation => CryptFailure::Allocation,
        _ => CryptFailure::Cancelled,
    }
}

fn access_failure(error: BifArgAccessRejection) -> CryptFailure {
    match error {
        BifArgAccessRejection::Projection(error) => projection_failure(error),
        _ => CryptFailure::Cancelled,
    }
}

fn install_failure(error: NativeCallInstallRejection) -> CryptFailure {
    match error {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => CryptFailure::Allocation,
        _ => CryptFailure::Cancelled,
    }
}

fn read_algorithm(args: BifArgs<'_>) -> Result<(), CryptFailure> {
    let algorithm = args
        .with_term_ref(0, |value| value.as_atom())
        .map_err(access_failure)?
        .map_err(projection_failure)?;
    match algorithm.as_ref().map(|atom| atom.as_str()) {
        Some("rsa") => Ok(()),
        Some("dss" | "ecdsa" | "eddsa") => Err(CryptFailure::Notsup),
        _ => Err(nif_badarg(244, 0, "Bad algorithm")),
    }
}

fn read_binary(args: BifArgs<'_>, index: usize) -> Result<Vec<u8>, CryptFailure> {
    args.with_term_ref(index, |value| value.as_binary_bytes())
        .map_err(access_failure)?
        .map_err(projection_failure)?
        .ok_or(nif_badarg(1342, index as i64, "Binary expected"))
}

fn read_flag(args: BifArgs<'_>, index: usize) -> Result<bool, CryptFailure> {
    let atom = args
        .with_term_ref(index, |value| value.as_atom())
        .map_err(access_failure)?
        .map_err(projection_failure)?;
    Ok(atom.as_ref().is_some_and(|value| value.as_str() == "true"))
}

fn read_key_parts(args: BifArgs<'_>, private: bool) -> Result<Vec<Vec<u8>>, CryptFailure> {
    let result = args.with_term_ref(2, |root| {
        let mut parts = Vec::new();
        let mut failure = None;
        let visit = root.visit_list(16, |item| {
            match item {
                TermRefListItem::Element(value) => match value.as_binary_bytes() {
                    Ok(Some(bytes)) => parts.push(bytes),
                    Ok(None) => failure = Some(key_error(private)),
                    Err(error) => failure = Some(projection_failure(error)),
                },
                TermRefListItem::ImproperTail(_) => failure = Some(key_error(private)),
            }
            failure.is_none()
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(RegionSetListVisit::Proper { elements }) if elements <= 16 => Ok(parts),
            Ok(_) => Err(key_error(private)),
            Err(error) => Err(projection_failure(error)),
        }
    });
    result.map_err(access_failure)?
}

fn key_error(private: bool) -> CryptFailure {
    if private {
        nif_badarg(506, 2, "Couldn't get RSA private key")
    } else {
        nif_badarg(698, 2, "Couldn't get RSA public key")
    }
}

fn public_key(parts: &[Vec<u8>]) -> Result<rsa::RsaPublicKey, CryptFailure> {
    if parts.len() != 2 {
        return Err(key_error(false));
    }
    let e = rsa::BigUint::from_bytes_be(&parts[0]);
    let n = rsa::BigUint::from_bytes_be(&parts[1]);
    rsa::RsaPublicKey::new(n, e).map_err(|_| key_error(false))
}

struct PrivateKey {
    exponent: num_bigint::BigUint,
    modulus: num_bigint::BigUint,
    private_exponent: num_bigint::BigUint,
    crt: Option<PrivateCrt>,
}

struct PrivateCrt {
    p: num_bigint::BigUint,
    q: num_bigint::BigUint,
    dp: num_bigint::BigUint,
    dq: num_bigint::BigUint,
    q_inverse: num_bigint::BigUint,
}

impl PrivateKey {
    fn size(&self) -> usize {
        self.modulus.to_bytes_be().len()
    }

    fn transform(&self, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
        use rand::RngCore;
        let failure = || nif_error(1474, "Couldn't get the result");
        if input.len() > self.size() {
            return Err(failure());
        }
        let source = num_bigint::BigUint::from_bytes_be(input);
        if source >= self.modulus {
            return Err(failure());
        }

        // RSA_set0_key accepts a 3-part key without recovering factors.
        // Blind both that route and the supplied 8-part CRT route before the
        // private exponentiation, then verify the public relation.
        let mut random = vec![0; self.size()];
        let mut rng = rand::rngs::OsRng;
        for _ in 0..32 {
            rng.fill_bytes(&mut random);
            let factor = num_bigint::BigUint::from_bytes_be(&random) % &self.modulus;
            if factor == num_bigint::BigUint::from(0u8) {
                continue;
            }
            let Some(inverse) = factor.modinv(&self.modulus) else {
                continue;
            };
            let blinded = (&source * factor.modpow(&self.exponent, &self.modulus)) % &self.modulus;
            let transformed = if let Some(crt) = &self.crt {
                let left = blinded.modpow(&crt.dp, &crt.p);
                let right = blinded.modpow(&crt.dq, &crt.q);
                let right_mod_p = &right % &crt.p;
                let difference = if left >= right_mod_p {
                    &left - &right_mod_p
                } else {
                    &crt.p + &left - &right_mod_p
                };
                let correction = (difference * &crt.q_inverse) % &crt.p;
                (right + &crt.q * correction) % &self.modulus
            } else {
                blinded.modpow(&self.private_exponent, &self.modulus)
            };
            let result = (transformed * inverse) % &self.modulus;
            if result.modpow(&self.exponent, &self.modulus) != source {
                return Err(failure());
            }
            return Ok(left_pad(&result.to_bytes_be(), self.size()));
        }
        Err(failure())
    }
}

fn private_key(parts: &[Vec<u8>]) -> Result<PrivateKey, CryptFailure> {
    if parts.len() != 3 && parts.len() != 8 {
        return Err(key_error(true));
    }
    let read = |index: usize| num_bigint::BigUint::from_bytes_be(&parts[index]);
    let exponent = read(0);
    let modulus = read(1);
    let private_exponent = read(2);
    if exponent == num_bigint::BigUint::from(0u8)
        || modulus <= num_bigint::BigUint::from(1u8)
        || private_exponent == num_bigint::BigUint::from(0u8)
    {
        return Err(key_error(true));
    }
    let crt = if parts.len() == 8 {
        let crt = PrivateCrt {
            p: read(3),
            q: read(4),
            dp: read(5),
            dq: read(6),
            q_inverse: read(7),
        };
        if crt.p == num_bigint::BigUint::from(0u8) || crt.q == num_bigint::BigUint::from(0u8) {
            return Err(key_error(true));
        }
        Some(crt)
    } else {
        None
    };
    Ok(PrivateKey {
        exponent,
        modulus,
        private_exponent,
        crt,
    })
}

#[derive(Clone, Debug)]
enum Padding {
    Pkcs1,
    Oaep(OaepOptions),
    X931,
    None,
}

#[derive(Clone, Debug)]
struct CryptOptions {
    padding: Padding,
    signature_md: Option<String>,
}

#[derive(Clone, Debug)]
struct OaepOptions {
    digest: String,
    mgf_digest: String,
    label: Vec<u8>,
}

fn read_options(args: BifArgs<'_>) -> Result<CryptOptions, CryptFailure> {
    let result = args.with_term_ref(3, |root| {
        let mut padding = "rsa_pkcs1_padding".to_string();
        let mut digest = None;
        let mut mgf_digest = None;
        let mut label = Vec::new();
        let mut signature_md = None;
        let mut failure = None;
        let visit = root.visit_list(1024, |item| {
            let TermRefListItem::Element(value) = item else {
                // OTP's while(enif_get_list_cell(...)) stops at an improper
                // final tail without inspecting it.
                return true;
            };
            let option = (|| {
                if value.tuple_arity().map_err(projection_failure)? != Some(2) {
                    return Err(nif_badarg(1214, 3, "Expect only two-tuples in the list"));
                }
                let name = value
                    .with_tuple_element(0, |key| key.as_atom())
                    .map_err(projection_failure)?
                    .ok_or(nif_badarg(1287, 3, "Unknown option"))?
                    .map_err(projection_failure)?
                    .ok_or(nif_badarg(1287, 3, "Unknown option"))?;
                let option_name = name.as_str();
                match option_name {
                    "rsa_padding" | "rsa_pad" => {
                        let value = value
                            .with_tuple_element(1, |item| item.as_atom())
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(
                                1239,
                                3,
                                "Bad padding type in option rsa_padding",
                            ))?
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(
                                1239,
                                3,
                                "Bad padding type in option rsa_padding",
                            ))?;
                        padding = value.as_str().to_owned();
                    }
                    "rsa_oaep_md" | "rsa_mgf1_md" | "signature_md" => {
                        let wrong_type = if option_name == "signature_md" {
                            "Atom expected as argument to option signature_md"
                        } else if option_name == "rsa_mgf1_md" {
                            "Atom expected as argument to option rsa_mgf1_md"
                        } else {
                            "Atom expected as argument to option rsa_oaep_md"
                        };
                        let value = value
                            .with_tuple_element(1, |item| item.as_atom())
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(1276, 3, wrong_type))?
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(1276, 3, wrong_type))?;
                        let digest_name = value.as_str().to_owned();
                        if !supported_digest(&digest_name) {
                            return Err(nif_badarg(278, 3, "Bad digest type"));
                        }
                        match option_name {
                            "rsa_oaep_md" => digest = Some(digest_name),
                            "rsa_mgf1_md" => mgf_digest = Some(digest_name),
                            "signature_md" => signature_md = Some(digest_name),
                            _ => unreachable!("matched digest option"),
                        }
                    }
                    "rsa_oaep_label" => {
                        label = value
                            .with_tuple_element(1, |item| item.as_binary_bytes())
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(
                                1268,
                                3,
                                "Binary expected for option rsa_oaep_label",
                            ))?
                            .map_err(projection_failure)?
                            .ok_or(nif_badarg(
                                1268,
                                3,
                                "Binary expected for option rsa_oaep_label",
                            ))?;
                    }
                    _ => return Err(nif_badarg(1287, 3, "Unknown option")),
                }
                Ok(())
            })();
            if let Err(error) = option {
                failure = Some(error);
            }
            failure.is_none()
        });
        if let Some(failure) = failure {
            return Err(failure);
        }
        match visit {
            Ok(
                RegionSetListVisit::Proper { elements } | RegionSetListVisit::Improper { elements },
            ) if elements <= 1024 => {}
            Ok(_) => return Err(nif_badarg(1185, 3, "Expected a list")),
            Err(error) => return Err(projection_failure(error)),
        }
        let padding = match padding.as_str() {
            "rsa_pkcs1_padding" => Padding::Pkcs1,
            "rsa_pkcs1_oaep_padding" => {
                let digest = digest.unwrap_or_else(|| "sha".to_string());
                Padding::Oaep(OaepOptions {
                    mgf_digest: mgf_digest.unwrap_or_else(|| digest.clone()),
                    digest,
                    label,
                })
            }
            "rsa_no_padding" => Padding::None,
            "rsa_x931_padding" => Padding::X931,
            "rsa_sslv23_padding" => return Err(CryptFailure::Notsup),
            _ => {
                return Err(nif_badarg(
                    1239,
                    3,
                    "Bad padding type in option rsa_padding",
                ));
            }
        };
        Ok(CryptOptions {
            padding,
            signature_md,
        })
    });
    result.map_err(access_failure)?
}

fn supported_digest(name: &str) -> bool {
    matches!(
        name,
        "sha"
            | "sha224"
            | "sha256"
            | "sha384"
            | "sha512"
            | "sha512_224"
            | "sha512_256"
            | "sha3_224"
            | "sha3_256"
            | "sha3_384"
            | "sha3_512"
            | "blake2b"
            | "blake2s"
            | "md5"
            | "md4"
            | "ripemd160"
            | "sm3"
    )
}

fn dynamic_digest(name: &str) -> Result<Box<dyn digest::DynDigest + Send + Sync>, CryptFailure> {
    use digest::Digest;
    Ok(match name {
        "sha" => Box::new(sha1::Sha1::new()),
        "sha224" => Box::new(sha2::Sha224::new()),
        "sha256" => Box::new(sha2::Sha256::new()),
        "sha384" => Box::new(sha2::Sha384::new()),
        "sha512" => Box::new(sha2::Sha512::new()),
        "sha512_224" => Box::new(sha2::Sha512_224::new()),
        "sha512_256" => Box::new(sha2::Sha512_256::new()),
        "sha3_224" => Box::new(sha3::Sha3_224::new()),
        "sha3_256" => Box::new(sha3::Sha3_256::new()),
        "sha3_384" => Box::new(sha3::Sha3_384::new()),
        "sha3_512" => Box::new(sha3::Sha3_512::new()),
        "blake2b" => Box::new(blake2::Blake2b512::new()),
        "blake2s" => Box::new(blake2::Blake2s256::new()),
        "md5" => Box::new(md5::Md5::new()),
        "md4" => Box::new(md4::Md4::new()),
        "ripemd160" => Box::new(ripemd::Ripemd160::new()),
        "sm3" => Box::new(sm3::Sm3::new()),
        _ => return Err(nif_badarg(278, 3, "Bad digest type")),
    })
}

fn mgf1_xor(output: &mut [u8], seed: &[u8], digest: &mut dyn digest::DynDigest) {
    for (counter, chunk) in output.chunks_mut(digest.output_size()).enumerate() {
        digest.update(seed);
        digest.update(&(counter as u32).to_be_bytes());
        let mask = digest.finalize_reset();
        for (byte, mask) in chunk.iter_mut().zip(mask.iter()) {
            *byte ^= mask;
        }
    }
}

// RFC 8017, section 7.1. The RustCrypto Oaep label field is a String, while
// OTP's EVP_PKEY_CTX_set0_rsa_oaep_label accepts every binary byte sequence.
fn oaep_encrypt(
    key: &rsa::RsaPublicKey,
    input: &[u8],
    options: &OaepOptions,
) -> Result<Vec<u8>, CryptFailure> {
    use rand::RngCore;
    use rsa::traits::PublicKeyParts;
    let mut digest = dynamic_digest(&options.digest)?;
    let mut mgf_digest = dynamic_digest(&options.mgf_digest)?;
    let h_len = digest.output_size();
    let k = key.size();
    if k < 2 * h_len + 2 || input.len() > k - 2 * h_len - 2 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    digest.update(&options.label);
    let label_hash = digest.finalize_reset();
    let mut encoded = vec![0; k];
    let (seed, db) = encoded[1..].split_at_mut(h_len);
    rand::rngs::OsRng.fill_bytes(seed);
    db[..h_len].copy_from_slice(&label_hash);
    let marker = db.len() - input.len() - 1;
    db[marker] = 1;
    db[marker + 1..].copy_from_slice(input);
    mgf1_xor(db, seed, mgf_digest.as_mut());
    mgf1_xor(seed, db, mgf_digest.as_mut());
    let number = rsa::BigUint::from_bytes_be(&encoded);
    let cipher = rsa::hazmat::rsa_encrypt(key, &number)
        .map_err(|_| nif_error(1474, "Couldn't get the result"))?;
    Ok(left_pad(&cipher.to_bytes_be(), k))
}

fn oaep_decrypt(
    key: &PrivateKey,
    input: &[u8],
    options: &OaepOptions,
) -> Result<Vec<u8>, CryptFailure> {
    let mut digest = dynamic_digest(&options.digest)?;
    let mut mgf_digest = dynamic_digest(&options.mgf_digest)?;
    let h_len = digest.output_size();
    let k = key.size();
    if k < 2 * h_len + 2 || input.len() != k {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let mut encoded = key.transform(input)?;
    let mut invalid = encoded[0];
    let (seed, db) = encoded[1..].split_at_mut(h_len);
    mgf1_xor(seed, db, mgf_digest.as_mut());
    mgf1_xor(db, seed, mgf_digest.as_mut());
    digest.update(&options.label);
    let label_hash = digest.finalize_reset();
    for (actual, expected) in db[..h_len].iter().zip(label_hash.iter()) {
        invalid |= actual ^ expected;
    }
    let mut separator = None;
    for (offset, byte) in db[h_len..].iter().enumerate() {
        if separator.is_none() {
            match byte {
                0 => {}
                1 => separator = Some(h_len + offset),
                _ => invalid = 1,
            }
        }
    }
    if invalid != 0 || separator.is_none() {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    Ok(db[separator.expect("checked OAEP separator") + 1..].to_vec())
}

fn left_pad(bytes: &[u8], width: usize) -> Vec<u8> {
    let mut out = vec![0; width.saturating_sub(bytes.len())];
    out.extend_from_slice(bytes);
    out
}

fn raw_public(key: &rsa::RsaPublicKey, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
    use rsa::traits::PublicKeyParts;
    if input.len() > key.size() {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let number = rsa::BigUint::from_bytes_be(input);
    if &number >= key.n() {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    Ok(left_pad(
        &number.modpow(key.e(), key.n()).to_bytes_be(),
        key.size(),
    ))
}

fn raw_private(key: &PrivateKey, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
    key.transform(input)
}

fn private_pkcs1_encrypt(key: &PrivateKey, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
    let k = key.size();
    if k < 11 || input.len() > k - 11 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let mut encoded = vec![0xff; k];
    encoded[0] = 0;
    encoded[1] = 1;
    encoded[k - input.len() - 1] = 0;
    encoded[k - input.len()..].copy_from_slice(input);
    key.transform(&encoded)
}

fn private_pkcs1_decrypt(key: &PrivateKey, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
    let decoded = key.transform(input)?;
    if decoded.len() < 11 || decoded[0] != 0 || decoded[1] != 2 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let separator = decoded[2..]
        .iter()
        .position(|byte| *byte == 0)
        .map(|offset| offset + 2)
        .ok_or(nif_error(1474, "Couldn't get the result"))?;
    if separator < 10 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    Ok(decoded[separator + 1..].to_vec())
}

fn recover_pkcs1(key: &rsa::RsaPublicKey, input: &[u8]) -> Result<Vec<u8>, CryptFailure> {
    let decoded = raw_public(key, input)?;
    if decoded.len() < 11 || decoded[0] != 0 || decoded[1] != 1 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let mut cursor = 2;
    while cursor < decoded.len() && decoded[cursor] == 0xff {
        cursor += 1;
    }
    if cursor < 10 || cursor >= decoded.len() || decoded[cursor] != 0 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    Ok(decoded[cursor + 1..].to_vec())
}

// OpenSSL's EVP_PKEY_sign and EVP_PKEY_verify_recover insert and remove the
// DigestInfo prefix for signature_md. These are the pinned OTP/OpenSSL DER
// encodings observed by recovering a signature without signature_md.
fn digest_info(name: &str) -> Option<(&'static [u8], usize)> {
    Some(match name {
        "sha" => (
            b"\x30\x21\x30\x09\x06\x05\x2b\x0e\x03\x02\x1a\x05\x00\x04\x14",
            20,
        ),
        "sha224" => (
            b"\x30\x2d\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x04\x05\x00\x04\x1c",
            28,
        ),
        "sha256" => (
            b"\x30\x31\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x01\x05\x00\x04\x20",
            32,
        ),
        "sha384" => (
            b"\x30\x41\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x02\x05\x00\x04\x30",
            48,
        ),
        "sha512" => (
            b"\x30\x51\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x03\x05\x00\x04\x40",
            64,
        ),
        "sha512_224" => (
            b"\x30\x2d\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x05\x05\x00\x04\x1c",
            28,
        ),
        "sha512_256" => (
            b"\x30\x31\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x06\x05\x00\x04\x20",
            32,
        ),
        "sha3_224" => (
            b"\x30\x2d\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x07\x05\x00\x04\x1c",
            28,
        ),
        "sha3_256" => (
            b"\x30\x31\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x08\x05\x00\x04\x20",
            32,
        ),
        "sha3_384" => (
            b"\x30\x41\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x09\x05\x00\x04\x30",
            48,
        ),
        "sha3_512" => (
            b"\x30\x51\x30\x0d\x06\x09\x60\x86\x48\x01\x65\x03\x04\x02\x0a\x05\x00\x04\x40",
            64,
        ),
        "md4" => (
            b"\x30\x20\x30\x0c\x06\x08\x2a\x86\x48\x86\xf7\x0d\x02\x04\x05\x00\x04\x10",
            16,
        ),
        "md5" => (
            b"\x30\x20\x30\x0c\x06\x08\x2a\x86\x48\x86\xf7\x0d\x02\x05\x05\x00\x04\x10",
            16,
        ),
        "ripemd160" => (
            b"\x30\x21\x30\x09\x06\x05\x2b\x24\x03\x02\x01\x05\x00\x04\x14",
            20,
        ),
        "sm3" => (
            b"\x30\x30\x30\x0c\x06\x08\x2a\x81\x1c\xcf\x55\x01\x83\x78\x05\x00\x04\x20",
            32,
        ),
        _ => return None,
    })
}

fn x931_trailer(name: &str) -> Option<u8> {
    // These are the hash IDs accepted by the pinned OpenSSL provider for
    // RSA_X931_PADDING. Other recognized digest names fail set_rsa_padding.
    Some(match name {
        "sha" => 0x33,
        "sha256" => 0x34,
        "sha512" => 0x35,
        "sha384" => 0x36,
        _ => return None,
    })
}

fn private_x931_encrypt(
    key: &PrivateKey,
    digest: &[u8],
    trailer: u8,
) -> Result<Vec<u8>, CryptFailure> {
    let k = key.size();
    if k < digest.len() + 5 {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let padding_len = k - digest.len() - 4;
    let mut encoded = vec![0xbb; k];
    encoded[0] = 0x6b;
    encoded[padding_len + 1] = 0xba;
    encoded[padding_len + 2..k - 2].copy_from_slice(digest);
    encoded[k - 2] = trailer;
    encoded[k - 1] = 0xcc;
    let direct = num_bigint::BigUint::from_bytes_be(&key.transform(&encoded)?);
    let complement = &key.modulus - &direct;
    Ok(left_pad(direct.min(complement).to_bytes_be().as_slice(), k))
}

fn public_x931_decrypt(
    key: &rsa::RsaPublicKey,
    input: &[u8],
    digest_len: usize,
    trailer: u8,
) -> Result<Vec<u8>, CryptFailure> {
    use rsa::traits::PublicKeyParts;
    let k = key.size();
    let mut encoded = raw_public(key, input)?;
    if encoded.first() != Some(&0x6b) {
        let direct = rsa::BigUint::from_bytes_be(&encoded);
        if &direct >= key.n() {
            return Err(nif_error(1474, "Couldn't get the result"));
        }
        encoded = left_pad(&(key.n() - direct).to_bytes_be(), k);
    }
    if k < digest_len + 5
        || encoded[0] != 0x6b
        || encoded[k - 2] != trailer
        || encoded[k - 1] != 0xcc
    {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    let separator = k - digest_len - 3;
    if encoded[1..separator].iter().any(|byte| *byte != 0xbb) || encoded[separator] != 0xba {
        return Err(nif_error(1474, "Couldn't get the result"));
    }
    Ok(encoded[separator + 1..k - 2].to_vec())
}

fn crypt(
    input: &[u8],
    parts: &[Vec<u8>],
    padding: &Padding,
    signature_md: Option<&str>,
    private: bool,
    encrypt: bool,
) -> Result<Vec<u8>, CryptFailure> {
    let signature_info = match signature_md {
        Some(name) => {
            Some(digest_info(name).ok_or(nif_error(1387, "Can't EVP_PKEY_CTX_set_signature_md"))?)
        }
        None => None,
    };
    if signature_info.is_some() && ((!private && encrypt) || (private && !encrypt)) {
        return Err(nif_error(1387, "Can't EVP_PKEY_CTX_set_signature_md"));
    }
    if ((private && encrypt) || (!private && !encrypt))
        && (matches!(padding, Padding::Oaep(_))
            || (signature_info.is_some() && matches!(padding, Padding::None)))
    {
        return Err(nif_error(1410, "Couldn't set rsa padding"));
    }
    match (private, encrypt) {
        (false, true) => {
            let key = public_key(parts)?;
            match padding {
                Padding::Pkcs1 => {
                    use rsa::pkcs1v15::EncryptingKey;
                    use rsa::traits::RandomizedEncryptor;
                    EncryptingKey::new(key)
                        .encrypt_with_rng(&mut rand::rngs::OsRng, input)
                        .map_err(|_| nif_error(1474, "Couldn't get the result"))
                }
                Padding::Oaep(options) => oaep_encrypt(&key, input, options),
                Padding::X931 => Err(nif_error(1474, "Couldn't get the result")),
                Padding::None => {
                    use rsa::traits::PublicKeyParts;
                    if input.len() != key.size() {
                        return Err(nif_error(1474, "Couldn't get the result"));
                    }
                    raw_public(&key, input)
                }
            }
        }
        (true, false) => {
            let key = private_key(parts)?;
            match padding {
                Padding::Pkcs1 => private_pkcs1_decrypt(&key, input),
                Padding::Oaep(options) => oaep_decrypt(&key, input, options),
                Padding::X931 => Err(nif_error(1474, "Couldn't get the result")),
                Padding::None => raw_private(&key, input),
            }
        }
        (true, true) => {
            let key = private_key(parts)?;
            match padding {
                Padding::Pkcs1 => {
                    let signed_input = if let Some((prefix, len)) = signature_info {
                        if input.len() != len {
                            return Err(nif_error(1474, "Couldn't get the result"));
                        }
                        [prefix, input].concat()
                    } else {
                        input.to_vec()
                    };
                    private_pkcs1_encrypt(&key, &signed_input)
                }
                Padding::None => {
                    if input.len() != key.size() {
                        return Err(nif_error(1474, "Couldn't get the result"));
                    }
                    raw_private(&key, input)
                }
                Padding::Oaep(_) => Err(nif_error(1410, "Couldn't set rsa padding")),
                Padding::X931 => {
                    let Some(name) = signature_md else {
                        return Err(nif_error(1410, "Couldn't set rsa padding"));
                    };
                    let Some(trailer) = x931_trailer(name) else {
                        return Err(nif_error(1410, "Couldn't set rsa padding"));
                    };
                    let (_, digest_len) = signature_info.expect("X9.31 has signature digest");
                    if input.len() != digest_len {
                        return Err(nif_error(1474, "Couldn't get the result"));
                    }
                    private_x931_encrypt(&key, input, trailer)
                }
            }
        }
        (false, false) => {
            let key = public_key(parts)?;
            match padding {
                Padding::Pkcs1 => {
                    let recovered = recover_pkcs1(&key, input)?;
                    if let Some((prefix, len)) = signature_info {
                        if signature_md == Some("sm3") {
                            return Err(nif_error(1474, "Couldn't get the result"));
                        }
                        if !recovered.starts_with(prefix) || recovered.len() != prefix.len() + len {
                            return Err(nif_error(1474, "Couldn't get the result"));
                        }
                        Ok(recovered[prefix.len()..].to_vec())
                    } else {
                        Ok(recovered)
                    }
                }
                Padding::None => raw_public(&key, input),
                Padding::Oaep(_) => Err(nif_error(1410, "Couldn't set rsa padding")),
                Padding::X931 => {
                    let Some(name) = signature_md else {
                        return Err(nif_error(1410, "Couldn't set rsa padding"));
                    };
                    let Some(trailer) = x931_trailer(name) else {
                        return Err(nif_error(1410, "Couldn't set rsa padding"));
                    };
                    let (_, digest_len) = signature_info.expect("X9.31 has signature digest");
                    public_x931_decrypt(&key, input, digest_len, trailer)
                }
            }
        }
    }
}

/// Private NIF used by the four `crypto.beam` RSA crypt wrappers.
#[dreamvm_bif_macro::bif(
    module = "crypto",
    name = "pkey_crypt_nif",
    arity = 6,
    cost = 100,
    visibility = "private_nif"
)]
pub fn bif_pkey_crypt_nif_6_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> NativeOutcome<'call> {
    if let Err(error) = read_algorithm(args) {
        return raise(call, error);
    }
    let input = match read_binary(args, 1) {
        Ok(input) => input,
        Err(error) => return raise(call, error),
    };
    let private = match read_flag(args, 4) {
        Ok(value) => value,
        Err(error) => return raise(call, error),
    };
    let encrypt = match read_flag(args, 5) {
        Ok(value) => value,
        Err(error) => return raise(call, error),
    };
    let parts = match read_key_parts(args, private) {
        Ok(parts) => parts,
        Err(error) => return raise(call, error),
    };
    let options = match read_options(args) {
        Ok(options) => options,
        Err(error) => return raise(call, error),
    };
    let bytes = match crypt(
        &input,
        &parts,
        &options.padding,
        options.signature_md.as_deref(),
        private,
        encrypt,
    ) {
        Ok(bytes) => bytes,
        Err(error) => return raise(call, error),
    };
    match call.return_binary(args, bytes) {
        Ok(outcome) => outcome,
        Err(error) => raise(call, install_failure(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // OTP 29.0.5 deterministic type-1 cipher for the committed RSA-2048 key.
    const E_HEX: &str = "010001";
    const N_HEX: &str = "BDB7E80BBEEC6C71D7FECD6ACACDC51BF3B5F49C5B29A32E7FC7DCDFF81C4862\
13904BAA6DBAF54265785887B64D9981983C27788D5C49FB8262ADE857B3F8A8F\
5284A563C680F02051E9792809FA32ABB26B9CE8877D96314A4C8B4A7C61E90C8\
2E46B5373836DF565B71D21D8DDAFC03B14ABB1855578E60177EA30EFAA8751A3\
ED1B087E954053002EEA0D675D22810CCD696BD1BB9F5EED5CB16131E28C3A827\
56324448BC1CFB8BFDEEEBA0FFCD3965217FE9145CECCB10B38AF546F3AB332EB\
3154C3B3696D57F943D9619C952E266A78B839820A515DAB6C7EEDE796284970\
1328CE65F9A7D632530CA37E59E26A5E5031C63A74B29E4B1F1F2BA9EA5";
    const D_HEX: &str = "09A8F896C884EF4CA8ABDFB7C555CEE88A73445E45C20BFE0D21971C8C5C9C4E\
EA2219C836C8233EDB3DD27C2E8B2AFACF4E98CFE99ABE65A110F73BF2634691\
0BD29E5E5FBB08B098A42321A18CFF58E8A8A323620D80332C54EBA74F37A64CC\
6F49C4313E9B7D98D63209B8B47B2D3CC3855CECB016570E971A8D012AE2EAF99\
4DA63AC394D0410BC8EA3333EC74ABAC85F03552D0FAFF14045A87335E592255B\
35DD4C3B4BF483616D8B264411DFF4575E2EB0879342A982AB76C81F89B7318E7\
3425FCE4CE34FA37DD552367F008F0231F565CAE088B47873422A1560F258E555\
4A591A70974399C8E98B8E230079E6630CD5C609E237A51366A4263F101";
    const CIPHER_HEX: &str = "07B2BC39232ADA7087C316D73308C241CCABC7B1768E20762775DC7056B0BCC5\
6751CB10A2073C504F64CFF4D692A905087D22BE27293467F39721FE88ABF662\
BAE0C76470672FF23F528F7FA9A6BB6FD8951465FCD45A748ECBE99449233A22\
FFEE63C86F6A46B4C0C1584BED69CD8C6DD4BE040F964672E2F2B5345976312B1\
E0BA23D82022CD2C0D44038966F1E57A1516D19E7BE12427EEC5C0122A05C00F8\
0E7BE973517F3625A9EF3C5EA421F929D975CAAD5A266ACA16B42729E95FB3D4D\
6DFDB436F9ACA670C35834D201A54807D8EEE07B9F3243B7D2D627191EC56498C\
E3D1000ACCBF0F7FD7523C0D04959B85FAC86DA465AA6E796E38271C84CD";

    fn unhex(source: &str) -> Vec<u8> {
        source
            .as_bytes()
            .chunks_exact(2)
            .map(|digits| {
                let text = std::str::from_utf8(digits).expect("ASCII hex");
                u8::from_str_radix(text, 16).expect("valid pinned hex")
            })
            .collect()
    }

    #[test]
    fn private_encrypt_matches_pinned_otp_and_public_decrypt_recovers() {
        let private = vec![unhex(E_HEX), unhex(N_HEX), unhex(D_HEX)];
        let public = private[..2].to_vec();
        let cipher = crypt(b"hi", &private, &Padding::Pkcs1, None, true, true).unwrap();
        assert_eq!(cipher, unhex(CIPHER_HEX));
        let plain = crypt(
            &unhex(CIPHER_HEX),
            &public,
            &Padding::Pkcs1,
            None,
            false,
            false,
        )
        .unwrap();
        assert_eq!(plain, b"hi");
    }

    #[test]
    fn oaep_and_no_padding_round_trip_with_selected_key_parts() {
        let private = vec![unhex(E_HEX), unhex(N_HEX), unhex(D_HEX)];
        let public = private[..2].to_vec();
        let oaep = Padding::Oaep(OaepOptions {
            digest: "sha256".to_string(),
            mgf_digest: "sha256".to_string(),
            label: b"otp-label".to_vec(),
        });
        let cipher = crypt(b"hi", &public, &oaep, None, false, true).unwrap();
        assert_eq!(
            crypt(&cipher, &private, &oaep, None, true, false).unwrap(),
            b"hi"
        );

        let mut block = vec![0; unhex(N_HEX).len()];
        *block.last_mut().unwrap() = 42;
        let cipher = crypt(&block, &public, &Padding::None, None, false, true).unwrap();
        assert_eq!(
            crypt(&cipher, &private, &Padding::None, None, true, false).unwrap(),
            block
        );
    }

    #[test]
    fn oaep_accepts_binary_label_outside_utf8() {
        let private = vec![unhex(E_HEX), unhex(N_HEX), unhex(D_HEX)];
        let public = private[..2].to_vec();
        let options = Padding::Oaep(OaepOptions {
            digest: "sha256".to_string(),
            mgf_digest: "sha256".to_string(),
            label: vec![255, 0, 128],
        });
        let ciphertext = crypt(b"oaep label bytes", &public, &options, None, false, true).unwrap();
        assert_eq!(
            crypt(&ciphertext, &private, &options, None, true, false).unwrap(),
            b"oaep label bytes"
        );
    }

    #[test]
    fn signature_md_inserts_and_recovers_otp_digest_info() {
        use sha2::Digest;
        let private = vec![unhex(E_HEX), unhex(N_HEX), unhex(D_HEX)];
        let public = private[..2].to_vec();
        let digest = sha2::Sha256::digest(b"hello");
        let signature = crypt(
            &digest,
            &private,
            &Padding::Pkcs1,
            Some("sha256"),
            true,
            true,
        )
        .unwrap();
        assert_eq!(
            crypt(
                &signature,
                &public,
                &Padding::Pkcs1,
                Some("sha256"),
                false,
                false
            )
            .unwrap(),
            digest.as_slice()
        );
        let unwrapped = crypt(&signature, &public, &Padding::Pkcs1, None, false, false).unwrap();
        assert_eq!(
            unwrapped,
            [digest_info("sha256").unwrap().0, digest.as_slice()].concat()
        );
        assert!(matches!(
            crypt(
                b"short",
                &private,
                &Padding::Pkcs1,
                Some("sha256"),
                true,
                true
            ),
            Err(CryptFailure::Nif { line: 1474, .. })
        ));
        assert!(matches!(
            crypt(
                b"short",
                &public,
                &Padding::Pkcs1,
                Some("sha256"),
                false,
                true
            ),
            Err(CryptFailure::Nif { line: 1387, .. })
        ));
    }

    #[test]
    fn private_key_geometry_and_supplied_crt_fields() {
        let component = |number: u32| number.to_be_bytes().to_vec();
        let bare = vec![component(17), component(3233), component(2753)];
        let mut crt = bare.clone();
        crt.extend([61, 53, 53, 49, 38].map(component));
        let input = [0, 42];
        assert_eq!(
            private_key(&bare).unwrap().transform(&input).unwrap(),
            private_key(&crt).unwrap().transform(&input).unwrap()
        );
        for length in [4, 5, 6, 7, 9] {
            let mut wrong = crt.clone();
            wrong.resize(length, component(1));
            assert!(private_key(&wrong).is_err());
        }
        // A corrupt CRT field must never yield a wrong answer. With a modulus
        // this small a random blinding factor can still land on the right
        // plaintext, so require only "correct or error", and that the
        // corruption is caught for at least one of many blinding draws.
        let expected = private_key(&bare).unwrap().transform(&input).unwrap();
        crt[5] = component(54);
        let corrupt = private_key(&crt).unwrap();
        let outcomes: Vec<_> = (0..64).map(|_| corrupt.transform(&input)).collect();
        assert!(
            outcomes
                .iter()
                .all(|outcome| outcome.as_ref().map_or(true, |bytes| *bytes == expected))
        );
        assert!(outcomes.iter().any(Result::is_err));
    }

    #[test]
    fn x931_signature_digest_round_trip() {
        use sha2::Digest;
        let private = vec![unhex(E_HEX), unhex(N_HEX), unhex(D_HEX)];
        let public = private[..2].to_vec();
        let digest = sha2::Sha256::digest(b"hello");
        let signature = crypt(
            &digest,
            &private,
            &Padding::X931,
            Some("sha256"),
            true,
            true,
        )
        .unwrap();
        assert_eq!(
            crypt(
                &signature,
                &public,
                &Padding::X931,
                Some("sha256"),
                false,
                false,
            )
            .unwrap(),
            digest.as_slice()
        );
        assert!(matches!(
            crypt(&digest, &private, &Padding::X931, None, true, true),
            Err(CryptFailure::Nif { line: 1410, .. })
        ));
    }
}
