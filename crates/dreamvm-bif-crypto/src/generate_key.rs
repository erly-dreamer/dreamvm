//! Selected private key-generation and agreement NIFs called by `crypto.beam`.
//!
//! OTP keeps the public `generate_key/{2,3}` and `compute_key/4` wrappers in
//! BEAM. Their private calls supply normalized binaries and curve definitions.

use dreamvm_resources::CancelToken;

#[derive(Clone, Copy, Debug)]
pub(crate) enum KeyFailure {
    Badarg,
    Notsup,
    Error,
    /// A supplied private key that the provider refuses to import
    /// (`evp.c`'s `EVP_PKEY_new_raw_private_key` failure).
    ImportPrivateKey,
    UnknownKeyType,
    /// `evp.c` refuses a supplied private key that is not a binary.
    PrivateKeyNotBinary,
    /// `dh.c` refuses a supplied private key that is neither a binary nor
    /// `undefined`.
    DhPrivateKey,
    GenerateCurveDefinition,
    ComputeCurveDefinition,
}

#[derive(Debug)]
pub(crate) struct RsaRequest {
    pub(crate) modulus_bits: usize,
    pub(crate) exponent: rsa::BigUint,
}

#[derive(Debug)]
pub(crate) struct RsaKeyBytes {
    pub(crate) components: Vec<Vec<u8>>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum RsaWorkError {
    LowLevel,
    Cancelled,
}

pub(crate) type RsaWorkResult = Result<RsaKeyBytes, RsaWorkError>;

pub(crate) fn rsa_generate_work(request: RsaRequest, cancel: CancelToken) -> RsaWorkResult {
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

fn random_secret_bytes(
    width: usize,
    top_byte_mask: u8,
    rng: &mut impl rand::RngCore,
) -> Result<Vec<u8>, KeyFailure> {
    let mut buf = vec![0_u8; width];
    rng.try_fill_bytes(&mut buf)
        .map_err(|_| KeyFailure::Error)?;
    if let Some(first) = buf.first_mut() {
        *first &= top_byte_mask;
    }
    Ok(buf)
}

pub(crate) fn generate_ec_named(
    curve: &str,
    private: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    generate_ec_named_with_rng(curve, private, &mut rand::rngs::OsRng)
}

fn generate_ec_named_with_rng(
    curve: &str,
    private: Option<&[u8]>,
    rng: &mut impl rand::RngCore,
) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    macro_rules! named_curve {
        ($secret:ty, $encoded:ty, $width:expr, $mask:expr) => {{
            let secret = match private {
                Some(bytes) => <$secret>::from_slice(&pad_scalar_be(bytes, $width)?)
                    .map_err(|_| KeyFailure::Badarg)?,
                None => {
                    let mut chosen = None;
                    for _ in 0..64 {
                        let candidate = random_secret_bytes($width, $mask, rng)?;
                        if let Ok(secret) = <$secret>::from_slice(&candidate) {
                            chosen = Some(secret);
                            break;
                        }
                    }
                    chosen.ok_or(KeyFailure::Error)?
                }
            };
            let public = <$encoded>::from(&secret.public_key());
            Ok((public.as_bytes().to_vec(), secret.to_bytes().to_vec()))
        }};
    }
    match curve {
        "secp256r1" | "prime256v1" => named_curve!(p256::SecretKey, p256::EncodedPoint, 32, 0xff),
        "secp384r1" => named_curve!(p384::SecretKey, p384::EncodedPoint, 48, 0xff),
        "secp521r1" => named_curve!(p521::SecretKey, p521::EncodedPoint, 66, 0x01),
        "secp256k1" => {
            use k256::elliptic_curve::sec1::ToEncodedPoint;
            let secret = match private {
                Some(bytes) => k256::SecretKey::from_slice(&pad_scalar_be(bytes, 32)?)
                    .map_err(|_| KeyFailure::Badarg)?,
                None => {
                    let mut chosen = None;
                    for _ in 0..64 {
                        let candidate = random_secret_bytes(32, 0xff, rng)?;
                        if let Ok(secret) = k256::SecretKey::from_slice(&candidate) {
                            chosen = Some(secret);
                            break;
                        }
                    }
                    chosen.ok_or(KeyFailure::Error)?
                }
            };
            let public = secret.public_key().to_encoded_point(false);
            Ok((public.as_bytes().to_vec(), secret.to_bytes().to_vec()))
        }
        _ => Err(KeyFailure::Notsup),
    }
}

pub(crate) fn compute_ec_named(
    curve: &str,
    other: &[u8],
    private: &[u8],
) -> Result<Vec<u8>, KeyFailure> {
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

pub(crate) fn generate_evp_key(
    curve: &str,
    private: Option<&[u8]>,
) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    generate_evp_key_with_rng(curve, private, &mut rand::rngs::OsRng)
}

fn generate_evp_key_with_rng(
    curve: &str,
    private: Option<&[u8]>,
    rng: &mut impl rand::RngCore,
) -> Result<(Vec<u8>, Vec<u8>), KeyFailure> {
    match curve {
        "x25519" => {
            use x25519_dalek::{PublicKey, StaticSecret};
            let scalar: [u8; 32] = if let Some(bytes) = private {
                bytes.try_into().map_err(|_| KeyFailure::Badarg)?
            } else {
                let mut scalar = [0_u8; 32];
                rng.try_fill_bytes(&mut scalar)
                    .map_err(|_| KeyFailure::Error)?;
                scalar
            };
            let secret = StaticSecret::from(scalar);
            let public = PublicKey::from(&secret);
            Ok((public.to_bytes().to_vec(), secret.to_bytes().to_vec()))
        }
        "x448" => {
            let scalar: [u8; 56] = if let Some(bytes) = private {
                bytes.try_into().map_err(|_| KeyFailure::Badarg)?
            } else {
                let mut scalar = [0_u8; 56];
                rng.try_fill_bytes(&mut scalar)
                    .map_err(|_| KeyFailure::Error)?;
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
            use crate::mlkem::{Variant, key_pair_from_expanded, key_pair_from_seed};
            let variant = Variant::from_atom(curve).ok_or(KeyFailure::Badarg)?;
            // OpenSSL imports a supplied private key and derives its public
            // key; a key that does not decode is refused, never replaced.
            match private {
                Some(expanded) => key_pair_from_expanded(variant, expanded)
                    .map_err(|_| KeyFailure::ImportPrivateKey),
                None => {
                    let mut seed = [0_u8; crate::mlkem::SEED_LEN];
                    rng.try_fill_bytes(&mut seed)
                        .map_err(|_| KeyFailure::Error)?;
                    Ok(key_pair_from_seed(variant, &seed))
                }
            }
        }
        "mldsa44" | "mldsa65" | "mldsa87" => {
            use crate::mldsa::{Variant, key_pair_from_expanded, key_pair_from_seed};
            let variant = Variant::from_atom(curve).ok_or(KeyFailure::Badarg)?;
            match private {
                Some(expanded) => key_pair_from_expanded(variant, expanded)
                    .map_err(|_| KeyFailure::ImportPrivateKey),
                None => {
                    let mut seed = [0_u8; crate::mldsa::SEED_LEN];
                    rng.try_fill_bytes(&mut seed)
                        .map_err(|_| KeyFailure::Error)?;
                    Ok(key_pair_from_seed(variant, &seed))
                }
            }
        }
        "ed448" => Err(KeyFailure::Notsup),
        _ => Err(KeyFailure::Badarg),
    }
}

pub(crate) fn compute_evp_key(
    curve: &str,
    other: &[u8],
    private: &[u8],
) -> Result<Vec<u8>, KeyFailure> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use num_bigint::BigUint;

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
    fn keygen_uses_fallible_rng_instead_of_panicking() {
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

        let mut rng = FailingRng;
        assert!(matches!(
            generate_evp_key_with_rng("x25519", None, &mut rng),
            Err(KeyFailure::Error)
        ));
        assert!(matches!(
            generate_evp_key_with_rng("x448", None, &mut rng),
            Err(KeyFailure::Error)
        ));
        for curve in ["secp256r1", "secp384r1", "secp521r1", "secp256k1"] {
            assert!(matches!(
                generate_ec_named_with_rng(curve, None, &mut rng),
                Err(KeyFailure::Error)
            ));
        }
        for curve in PQ_CURVES.map(|(curve, ..)| curve) {
            assert!(matches!(
                generate_evp_key_with_rng(curve, None, &mut rng),
                Err(KeyFailure::Error)
            ));
        }
    }

    /// `(curve, public bytes, expanded private bytes)` as the pinned OTP's
    /// `crypto:generate_key(Curve, [])` sizes them.
    const PQ_CURVES: [(&str, usize, usize); 6] = [
        ("mlkem512", 800, 1632),
        ("mlkem768", 1184, 2400),
        ("mlkem1024", 1568, 3168),
        ("mldsa44", 1312, 2560),
        ("mldsa65", 1952, 4032),
        ("mldsa87", 2592, 4896),
    ];

    /// The pinned OTP's `crypto:generate_key(Curve, [], Priv)` imports the
    /// supplied expanded private key and returns it with its public key.
    #[test]
    fn pq_generation_imports_a_supplied_private_key() {
        for (curve, public_len, private_len) in PQ_CURVES {
            let (public, private) = generate_evp_key(curve, None).unwrap();
            assert_eq!((public.len(), private.len()), (public_len, private_len));
            let (again, kept) = generate_evp_key(curve, Some(&private)).unwrap();
            assert_eq!((again, kept), (public, private), "{curve}");
        }
    }

    /// The pinned OTP refuses an expanded private key that is the wrong size
    /// or not self-consistent (`Can't EVP_PKEY_new_raw_private_key`) instead
    /// of generating a different key.
    #[test]
    fn pq_generation_refuses_an_invalid_supplied_private_key() {
        for (curve, _, private_len) in PQ_CURVES {
            let (_, mut private) = generate_evp_key(curve, None).unwrap();
            assert!(matches!(
                generate_evp_key(curve, Some(&private[..private_len - 1])),
                Err(KeyFailure::ImportPrivateKey)
            ));
            assert!(matches!(
                generate_evp_key(curve, Some(&[1, 2, 3])),
                Err(KeyFailure::ImportPrivateKey)
            ));
            // Break the embedded public-key hash (ML-KEM) or `tr` (ML-DSA).
            let hash_or_tr = if curve.starts_with("mlkem") {
                private_len - 33
            } else {
                64
            };
            private[hash_or_tr] ^= 0x80;
            assert!(
                matches!(
                    generate_evp_key(curve, Some(&private)),
                    Err(KeyFailure::ImportPrivateKey)
                ),
                "{curve}"
            );
        }
    }

    /// Deterministic private-key mutations: `(name, bytes)`, with the
    /// unmodified key first.
    fn pq_import_mutations(curve: &str, private: &[u8]) -> Vec<(&'static str, Vec<u8>)> {
        let mutate = |name, edit: &dyn Fn(&mut Vec<u8>)| {
            let mut bytes = private.to_vec();
            edit(&mut bytes);
            (name, bytes)
        };
        let mut cases = vec![mutate("unchanged", &|_| {})];
        if let Some(k) = match curve {
            "mlkem512" => Some(2),
            "mlkem768" => Some(3),
            "mlkem1024" => Some(4),
            _ => None,
        } {
            // dk = ByteEncode12(s) | ek | H(ek) | z, with 12-bit coefficients.
            let secret = k * 384;
            cases.extend([
                mutate("first coefficient is q", &|b| {
                    b[0] = 0x01;
                    b[1] = (b[1] & 0xf0) | 0x0d;
                }),
                mutate("first coefficient is 4095", &|b| {
                    b[0] = 0xff;
                    b[1] |= 0x0f;
                }),
                mutate("second coefficient is q", &|b| {
                    b[1] = (b[1] & 0x0f) | 0x10;
                    b[2] = 0xd0;
                }),
                mutate("last coefficient is q", &|b| {
                    b[secret - 2] = (b[secret - 2] & 0x0f) | 0x10;
                    b[secret - 1] = 0xd0;
                }),
                mutate("coefficient bit flipped", &|b| b[7] ^= 1),
                mutate("coefficient incremented", &|b| {
                    b[150] = b[150].wrapping_add(1)
                }),
                mutate("last coefficient incremented", &|b| {
                    b[secret - 3] = b[secret - 3].wrapping_add(1);
                }),
                mutate("public key flipped", &|b| b[secret + 10] ^= 1),
                mutate("hash flipped", &|b| {
                    let n = b.len();
                    b[n - 33] ^= 0x80;
                }),
                mutate("implicit rejection secret flipped", &|b| {
                    let n = b.len();
                    b[n - 1] ^= 1;
                }),
            ]);
        } else {
            // sk = rho | K | tr | s1 | s2 | t0.
            let (columns, rows, poly) = match curve {
                "mldsa44" => (4, 4, 96),
                "mldsa65" => (5, 6, 128),
                _ => (7, 8, 96),
            };
            let s1 = 128;
            let s2 = s1 + columns * poly;
            let t0 = s2 + rows * poly;
            cases.extend([
                mutate("rho flipped", &|b| b[0] ^= 1),
                mutate("K flipped", &|b| b[32] ^= 1),
                mutate("tr flipped", &|b| b[64] ^= 1),
                mutate("s1 coefficient out of range", &|b| b[s1 + 3] = 0xff),
                mutate("s2 coefficient out of range", &|b| b[s2 + 3] = 0xff),
                mutate("s1 flipped within range", &|b| b[s1] ^= 1),
                mutate("s2 flipped within range", &|b| b[s2 + 40] ^= 1),
                mutate("first t0 coefficient flipped", &|b| b[t0] ^= 1),
                mutate("last t0 coefficient flipped", &|b| {
                    let n = b.len();
                    b[n - 1] ^= 1;
                }),
                mutate("middle t0 bit flipped", &|b| b[t0 + 700] ^= 0x10),
            ]);
        }
        cases
    }

    /// ML-KEM secret coefficients must be below q, and ML-DSA keys must be
    /// consistent in range, `t0` and `tr`, with `K` free: the same decisions as
    /// the differential test below, without needing OTP installed.
    #[test]
    fn pq_generation_refuses_non_canonical_and_inconsistent_keys() {
        const FREE: [&str; 2] = ["unchanged", "implicit rejection secret flipped"];
        for (curve, ..) in PQ_CURVES {
            let (_, private) = generate_evp_key(curve, None).unwrap();
            for (name, bytes) in pq_import_mutations(curve, &private) {
                let accepted = generate_evp_key(curve, Some(&bytes)).is_ok();
                let expected = FREE.contains(&name) || name == "K flipped";
                assert_eq!(accepted, expected, "{curve}: {name}");
            }
        }
    }

    /// The pinned OTP and this crate accept and refuse the same private keys:
    /// canonical ML-KEM secret coefficients, and ML-DSA coefficient ranges,
    /// `t0` and `tr`, with `K` unchecked.
    #[cfg(unix)]
    #[test]
    fn pq_private_key_import_agrees_with_pinned_otp() {
        use dreamvm_test_toolchain::OtpInstallation;
        use std::fmt::Write as _;
        use std::process::Command;

        let mut input = String::new();
        let mut expected = Vec::new();
        for (curve, ..) in PQ_CURVES {
            let (_, private) = generate_evp_key(curve, None).unwrap();
            for (name, bytes) in pq_import_mutations(curve, &private) {
                let hex = bytes.iter().fold(String::new(), |mut hex, byte| {
                    write!(hex, "{byte:02x}").unwrap();
                    hex
                });
                writeln!(input, "{curve} {hex}").unwrap();
                expected.push((curve, name, generate_evp_key(curve, Some(&bytes)).is_ok()));
            }
        }
        let scratch =
            std::env::temp_dir().join(format!("dreamvm-pq-import-{}", std::process::id()));
        std::fs::write(&scratch, input).unwrap();

        let otp = OtpInstallation::discover().expect("pinned OTP installation");
        otp.require_pinned_version().unwrap();
        let eval = format!(
            "{{ok, File}} = file:read_file(\"{}\"), \
             lists:foreach(fun(Line) -> \
               [Curve, Hex] = binary:split(Line, <<\" \">>), \
               Key = binary:decode_hex(Hex), \
               Verdict = try crypto:generate_key(binary_to_atom(Curve), [], Key) of \
                 {{_, _}} -> accepted catch _:_ -> refused end, \
               io:format(\"~s~n\", [Verdict]) \
             end, binary:split(File, <<\"\\n\">>, [global, trim])), halt().",
            scratch.display()
        );
        let mut command = Command::new(otp.executable("erl").unwrap());
        command.args([
            "+S",
            "1",
            "-noshell",
            "-boot",
            "no_dot_erlang",
            "-eval",
            &eval,
        ]);
        let output = dreamvm_test_toolchain::output_bounded(
            &mut command,
            std::time::Duration::from_secs(60),
        );
        let _ = std::fs::remove_file(&scratch);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let output = String::from_utf8(output.stdout).unwrap();
        let verdicts: Vec<_> = output.lines().collect();
        assert_eq!(verdicts.len(), expected.len(), "{output}");
        for ((curve, name, ours), theirs) in expected.into_iter().zip(verdicts) {
            assert_eq!(
                if ours { "accepted" } else { "refused" },
                theirs,
                "{curve}: {name}"
            );
        }
    }
}
