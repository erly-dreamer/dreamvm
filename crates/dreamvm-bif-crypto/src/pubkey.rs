//! Public-key cryptography BIFs:
//! - `crypto:mod_pow/3` -- bignum modular exponentiation.
//! - `crypto:public_encrypt/4` -- RSA PKCS1v1.5 / OAEP encryption with public key.
//! - `crypto:private_decrypt/4` -- RSA PKCS1v1.5 / OAEP decryption with private key.
//! - `crypto:sign/4` -- RSA and ECDSA signing.
//! - `crypto:verify/5` -- RSA and ECDSA verification.
//!
//! ## OTP key format
//!
//! RSA public key:  `[E, N]`         -- each element is a `key_integer()`.
//! RSA private key: `[E, N, D]`      -- 3-element or 8-element CRT form.
//! ECDSA private:   `[D, Curve]`     -- D as `key_integer()`, Curve as atom.
//! ECDSA public:    `[Point, Curve]` -- Point as uncompressed SEC1 binary.
//!
//! `key_integer() :: integer() | binary()` (big-endian unsigned in either form).
//!
//! OTP source: `lib/crypto/src/crypto.erl`, types `rsa_public/0`, `rsa_private/0`,
//!             `ecdsa_public/0`, `ecdsa_private/0`, `format_pkey/2`.
//!
//! ## mod_pow/3
//!
//! `crypto:mod_pow(Base, Exponent, Modulus) -> binary() | error`.
//! All three arguments are `key_integer()`. Returns a big-endian binary or
//! the atom `error` if the modulus is zero. OTP: `<<0>>` for zero result.
//! Backend: `num-bigint::BigUint::modpow`.
//!
//! ## RSA padding
//!
//! `public_encrypt/4` + `private_decrypt/4`: `{rsa_padding, rsa_pkcs1_padding}`
//! (default PKCS1v1.5) or `{rsa_padding, rsa_pkcs1_oaep_padding}` (OAEP-SHA256).
//!
//! `sign/4` + `verify/5`: PKCS1v1.5.
//!
//! ## ECDSA curves
//!
//! `secp256r1` / `prime256v1` with `sha256` (via `p256` crate).
//! `secp384r1` with `sha384` (via `p384` crate).

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use num_bigint::{BigUint, Sign};
use num_traits::Zero;

use crate::hash::{atom_badarg, atom_notsup, flatten_iodata};

// ---------------------------------------------------------------------------
// key_integer() helpers
// ---------------------------------------------------------------------------

pub(crate) fn key_integer_to_biguint(t: &Term) -> Result<BigUint, Exception> {
    match &t.0 {
        Repr::Binary(b) => Ok(BigUint::from_bytes_be(b)),
        Repr::Int(n) if *n >= 0 => Ok(BigUint::from(*n as u64)),
        Repr::BigInt(b) => {
            let (sign, digits) = b.to_u32_digits();
            if sign == Sign::Minus {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            let mut bytes: Vec<u8> = Vec::new();
            for d in digits.iter().rev() {
                bytes.extend_from_slice(&d.to_be_bytes());
            }
            Ok(BigUint::from_bytes_be(&bytes))
        }
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

fn biguint_to_term(n: &BigUint) -> Term {
    let bytes = n.to_bytes_be();
    Term(Repr::Binary(bytes))
}

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

fn collect_list(t: &Term) -> Result<Vec<Term>, Exception> {
    let mut out = Vec::new();
    let mut cursor = t;
    loop {
        match &cursor.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = cell.as_ref();
                out.push(head.clone());
                cursor = tail;
            }
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// RSA key parsing
// ---------------------------------------------------------------------------

/// Convert our `num_bigint::BigUint` to the `rsa` crate's internal `BigUint`
/// (which is `num-bigint-dig`) by going through bytes.
pub(crate) fn to_rsa_biguint(n: &BigUint) -> rsa::BigUint {
    rsa::BigUint::from_bytes_be(&n.to_bytes_be())
}

fn parse_rsa_public_key(key_list: &Term) -> Result<rsa::RsaPublicKey, Exception> {
    let items = collect_list(key_list)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let e = to_rsa_biguint(&key_integer_to_biguint(&items[0])?);
    let n = to_rsa_biguint(&key_integer_to_biguint(&items[1])?);
    rsa::RsaPublicKey::new(n, e).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))
}

fn parse_rsa_private_key(key_list: &Term) -> Result<rsa::RsaPrivateKey, Exception> {
    let items = collect_list(key_list)?;
    if items.len() < 3 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let e = to_rsa_biguint(&key_integer_to_biguint(&items[0])?);
    let n = to_rsa_biguint(&key_integer_to_biguint(&items[1])?);
    let d = to_rsa_biguint(&key_integer_to_biguint(&items[2])?);
    let primes = if items.len() >= 5 {
        vec![
            to_rsa_biguint(&key_integer_to_biguint(&items[3])?),
            to_rsa_biguint(&key_integer_to_biguint(&items[4])?),
        ]
    } else {
        vec![]
    };
    rsa::RsaPrivateKey::from_components(n, e, d, primes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))
}

// ---------------------------------------------------------------------------
// BIF: mod_pow/3
// ---------------------------------------------------------------------------

/// `crypto:mod_pow(Base, Exponent, Modulus) -> binary() | error`
///
/// Computes `Base^Exponent mod Modulus`.
/// Returns big-endian binary. Returns atom `error` if modulus is zero.
/// OTP: `<<0>>` maps to `error` per OTP source `lib/crypto/src/crypto.erl:mod_pow/3`.
///
/// OTP source: `lib/crypto/src/crypto.erl:mod_pow/3`.
/// Backend: `num-bigint::BigUint::modpow`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "mod_pow", arity = 3, cost = 50)]
pub fn bif_mod_pow_3(base: Term, exponent: Term, modulus: Term) -> Result<Term, Exception> {
    let b = term_to_biguint(&base)?;
    let e = term_to_biguint(&exponent)?;
    let m = term_to_biguint(&modulus)?;

    if m.is_zero() {
        static ERR: OnceLock<erly_symbols::Atom> = OnceLock::new();
        let a = ERR.get_or_init(|| erly_symbols::Atom::from_utf8(b"error").expect("ascii"));
        return Ok(Term::atom(a.clone()));
    }

    let result = b.modpow(&e, &m);
    // OTP: zero result encodes as <<0>>, not as the `error` atom.
    Ok(biguint_to_term(&result))
}

fn term_to_biguint(t: &Term) -> Result<BigUint, Exception> {
    key_integer_to_biguint(t)
}

// ---------------------------------------------------------------------------
// BIF: public_encrypt/4
// ---------------------------------------------------------------------------

/// `crypto:public_encrypt(rsa, PlainText, PublicKey, Options) -> CipherText`
///
/// RSA PKCS1v1.5 (default) or OAEP-SHA256 encryption.
///
/// OTP source: `lib/crypto/src/crypto.erl:public_encrypt/4`
#[dreamvm_bif_macro::bif(module = "crypto", name = "public_encrypt", arity = 4, cost = 100)]
pub fn bif_public_encrypt_4(
    alg: Term,
    plaintext: Term,
    public_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg)?;
    let pt = flatten_iodata(&plaintext)?;
    let pub_key = parse_rsa_public_key(&public_key)?;
    let padding = parse_rsa_padding(&options)?;

    use rand::rngs::OsRng;
    use rsa::traits::RandomizedEncryptor;

    let ct = match padding {
        RsaPadding::Pkcs1 => {
            use rsa::pkcs1v15::EncryptingKey;
            EncryptingKey::new(pub_key)
                .encrypt_with_rng(&mut OsRng, &pt)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::Oaep => {
            use rsa::oaep::EncryptingKey;
            EncryptingKey::<sha2::Sha256>::new(pub_key)
                .encrypt_with_rng(&mut OsRng, &pt)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
    };

    Ok(Term(Repr::Binary(ct)))
}

// ---------------------------------------------------------------------------
// BIF: private_decrypt/4
// ---------------------------------------------------------------------------

/// `crypto:private_decrypt(rsa, CipherText, PrivateKey, Options) -> PlainText`
///
/// OTP source: `lib/crypto/src/crypto.erl:private_decrypt/4`
#[dreamvm_bif_macro::bif(module = "crypto", name = "private_decrypt", arity = 4, cost = 100)]
pub fn bif_private_decrypt_4(
    alg: Term,
    ciphertext: Term,
    private_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg)?;
    let ct = flatten_iodata(&ciphertext)?;
    let priv_key = parse_rsa_private_key(&private_key)?;
    let padding = parse_rsa_padding(&options)?;

    use rand::rngs::OsRng;
    use rsa::traits::RandomizedDecryptor;

    let pt = match padding {
        RsaPadding::Pkcs1 => {
            use rsa::pkcs1v15::DecryptingKey;
            DecryptingKey::new(priv_key)
                .decrypt_with_rng(&mut OsRng, &ct)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::Oaep => {
            use rsa::oaep::DecryptingKey;
            DecryptingKey::<sha2::Sha256>::new(priv_key)
                .decrypt_with_rng(&mut OsRng, &ct)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
    };

    Ok(Term(Repr::Binary(pt)))
}

// ---------------------------------------------------------------------------
// RSA helpers
// ---------------------------------------------------------------------------

fn require_rsa_alg(alg: &Term) -> Result<(), Exception> {
    match &alg.0 {
        Repr::Atom(a) if a.atom().as_str() == "rsa" => Ok(()),
        Repr::Atom(_) => Err(Exception::error(Term::atom(atom_notsup().clone()))),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

enum RsaPadding {
    Pkcs1,
    Oaep,
}

fn parse_rsa_padding(options: &Term) -> Result<RsaPadding, Exception> {
    let mut padding = RsaPadding::Pkcs1;
    let mut cursor = options;
    loop {
        match &cursor.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let (head, tail) = cell.as_ref();
                if let Repr::Tuple(pair) = &head.0
                    && pair.len() == 2
                    && let (Repr::Atom(k), Repr::Atom(v)) = (&pair[0].0, &pair[1].0)
                    && k.atom().as_str() == "rsa_padding"
                {
                    padding = match v.atom().as_str() {
                        "rsa_pkcs1_padding" => RsaPadding::Pkcs1,
                        "rsa_pkcs1_oaep_padding" => RsaPadding::Oaep,
                        _ => {
                            return Err(Exception::error(Term::atom(atom_notsup().clone())));
                        }
                    };
                }
                cursor = tail;
            }
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }
    Ok(padding)
}

// ---------------------------------------------------------------------------
// BIF: sign/4
// ---------------------------------------------------------------------------

/// `crypto:sign(Algorithm, DigestType, Data, Key) -> Signature`
///
/// - `rsa` + `sha` | `sha256` | `sha384` | `sha512`: PKCS1v1.5 signing.
///   Key = `[E, N, D]` (or CRT form).
/// - `ecdsa` + `sha256`: secp256r1 via `p256` crate.
/// - `ecdsa` + `sha384`: secp384r1 via `p384` crate.
///
/// Data may be `iodata()` (to be hashed internally) or `{digest, Binary}`
/// (pre-hashed; passed directly to the RSA primitive).
///
/// OTP source: `lib/crypto/src/crypto.erl:sign/4`
#[dreamvm_bif_macro::bif(module = "crypto", name = "sign", arity = 4, cost = 100)]
pub fn bif_sign_4(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    key: Term,
) -> Result<Term, Exception> {
    let algo = match &algorithm.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    match algo.as_str() {
        "rsa" => rsa_sign(&digest_type, &data, &key),
        "ecdsa" => ecdsa_sign(&digest_type, &data, &key),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

// ---------------------------------------------------------------------------
// BIF: verify/5
// ---------------------------------------------------------------------------

/// `crypto:verify(Algorithm, DigestType, Data, Signature, Key) -> boolean()`
///
/// - `rsa` + sha types: PKCS1v1.5 verification. Key = `[E, N]` (public).
/// - `ecdsa` + `sha256`: secp256r1.
/// - `ecdsa` + `sha384`: secp384r1.
///
/// Returns `true` or `false`.
///
/// OTP source: `lib/crypto/src/crypto.erl:verify/5`
#[dreamvm_bif_macro::bif(module = "crypto", name = "verify", arity = 5, cost = 80)]
pub fn bif_verify_5(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    signature: Term,
    key: Term,
) -> Result<Term, Exception> {
    let algo = match &algorithm.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let verified = match algo.as_str() {
        "rsa" => rsa_verify(&digest_type, &data, &signature, &key)?,
        "ecdsa" => ecdsa_verify(&digest_type, &data, &signature, &key)?,
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = if verified {
        TRUE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("ascii"))
    } else {
        FALSE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("ascii"))
    };
    Ok(Term::atom(atom.clone()))
}

// ---------------------------------------------------------------------------
// Data helpers
// ---------------------------------------------------------------------------

/// Extract message bytes: `iodata()` or `{digest, Binary}`.
fn get_message_bytes(data: &Term) -> Result<Vec<u8>, Exception> {
    match &data.0 {
        Repr::Tuple(parts) if parts.len() == 2 => {
            if let Repr::Atom(a) = &parts[0].0
                && a.atom().as_str() == "digest"
            {
                return flatten_iodata(&parts[1]);
            }
            flatten_iodata(data)
        }
        _ => flatten_iodata(data),
    }
}

// ---------------------------------------------------------------------------
// RSA sign / verify
// ---------------------------------------------------------------------------

fn rsa_sign(digest_type: &Term, data: &Term, key: &Term) -> Result<Term, Exception> {
    let dt = match &digest_type.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let msg = get_message_bytes(data)?;
    let priv_key = parse_rsa_private_key(key)?;

    use rand::rngs::OsRng;
    use rsa::signature::RandomizedSigner;

    macro_rules! do_sign {
        ($D:ty) => {{
            use rsa::pkcs1v15::SigningKey;
            let sk = SigningKey::<$D>::new(priv_key);
            use rsa::signature::SignatureEncoding;
            sk.sign_with_rng(&mut OsRng, &msg).to_bytes().to_vec()
        }};
    }

    let sig = match dt.as_str() {
        "sha" | "sha1" => do_sign!(sha1::Sha1),
        "sha256" => do_sign!(sha2::Sha256),
        "sha384" => do_sign!(sha2::Sha384),
        "sha512" => do_sign!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    Ok(Term(Repr::Binary(sig)))
}

fn rsa_verify(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let dt = match &digest_type.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let msg = get_message_bytes(data)?;
    let sig_bytes = flatten_iodata(signature)?;
    let pub_key = parse_rsa_public_key(key)?;

    use rsa::signature::Verifier;

    macro_rules! do_verify {
        ($D:ty) => {{
            use rsa::pkcs1v15::{Signature, VerifyingKey};
            let vk = VerifyingKey::<$D>::new(pub_key);
            let sig = Signature::try_from(sig_bytes.as_slice())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            vk.verify(&msg, &sig).is_ok()
        }};
    }

    let ok = match dt.as_str() {
        "sha" | "sha1" => do_verify!(sha1::Sha1),
        "sha256" => do_verify!(sha2::Sha256),
        "sha384" => do_verify!(sha2::Sha384),
        "sha512" => do_verify!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    Ok(ok)
}

// ---------------------------------------------------------------------------
// ECDSA sign / verify
// ---------------------------------------------------------------------------

fn ecdsa_sign(digest_type: &Term, data: &Term, key: &Term) -> Result<Term, Exception> {
    let dt = match &digest_type.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let msg = get_message_bytes(data)?;

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let priv_bytes = key_integer_to_biguint(&items[0])?.to_bytes_be();
    let curve = match &items[1].0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match (curve.as_str(), dt.as_str()) {
        ("secp256r1" | "prime256v1", "sha256") => {
            use p256::ecdsa::signature::Signer;
            use p256::ecdsa::{Signature, SigningKey};
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk.sign(&msg);
            Ok(Term(Repr::Binary(sig.to_der().as_bytes().to_vec())))
        }
        ("secp384r1", "sha384") => {
            use p384::ecdsa::signature::Signer;
            use p384::ecdsa::{Signature, SigningKey};
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk.sign(&msg);
            Ok(Term(Repr::Binary(sig.to_der().as_bytes().to_vec())))
        }
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

fn ecdsa_verify(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let dt = match &digest_type.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let msg = get_message_bytes(data)?;
    let sig_bytes = flatten_iodata(signature)?;

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let point_bytes = match &items[0].0 {
        Repr::Binary(b) => b.clone(),
        _ => key_integer_to_biguint(&items[0])?.to_bytes_be(),
    };
    let curve = match &items[1].0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match (curve.as_str(), dt.as_str()) {
        ("secp256r1" | "prime256v1", "sha256") => {
            use p256::ecdsa::signature::Verifier;
            use p256::ecdsa::{Signature, VerifyingKey};
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig = Signature::from_der(&sig_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            Ok(vk.verify(&msg, &sig).is_ok())
        }
        ("secp384r1", "sha384") => {
            use p384::ecdsa::signature::Verifier;
            use p384::ecdsa::{Signature, VerifyingKey};
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig = Signature::from_der(&sig_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            Ok(vk.verify(&msg, &sig).is_ok())
        }
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}
