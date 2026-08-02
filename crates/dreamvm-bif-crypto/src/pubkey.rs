//! Public-key cryptography BIFs:
//! - `crypto:mod_pow/3`: bignum modular exponentiation.
//! - `crypto:public_encrypt/4`: RSA PKCS1v1.5 / OAEP encryption with public key.
//! - `crypto:private_decrypt/4`: RSA PKCS1v1.5 / OAEP decryption with private key.
//! - `crypto:sign/4`: RSA and ECDSA signing.
//! - `crypto:verify/5`: RSA and ECDSA verification.
//!
//! ## OTP key format
//!
//! RSA public key:  `[E, N]`         (each element is a `key_integer()`).
//! RSA private key: `[E, N, D]`      (3-element or 8-element CRT form).
//! ECDSA private:   `[D, Curve]`     (D as `key_integer()`, Curve as atom).
//! ECDSA public:    `[Point, Curve]` (Point as uncompressed SEC1 binary).
//!
//! `key_integer() :: integer() | binary()`. Binary values are big-endian
//! unsigned magnitudes. OTP's Erlang wrapper first encodes integer values as
//! minimal two's-complement bytes, which the native crypto backend then reads
//! as an unsigned magnitude; DREAM preserves that distinction for negative
//! integers as well as positive ones.
//!
//! ## mod_pow/3
//!
//! `crypto:mod_pow(Base, Exponent, Modulus) -> binary()`.
//! All three arguments are `key_integer()`. Returns the result as a minimal
//! big-endian binary; a zero result is `<<>>` (not `<<0>>`). A zero modulus
//! raises `error:badarg` (OTP/OpenSSL reject it). Both behaviours probed live
//! against OTP 29.0.1. Backend: `num-bigint::BigUint::modpow`.
//!
//! ## Scheduling
//!
//! OTP registers `mod_exp_nif`, `pkey_crypt_nif`, `pkey_sign_nif`, and
//! `pkey_verify_nif` as ordinary NIFs. Only the separate
//! `pkey_sign_heavy_nif` entry is dirty CPU work, and OTP 29 routes only
//! SLH-DSA signing through it. DREAM preserves that split: modular
//! exponentiation, RSA encrypt/decrypt, and the ordinary sign/verify algorithms
//! return directly. The default RSA public-key backend bounds moduli at 4096
//! bits, and the supported EC and EdDSA curves have fixed widths. Variable
//! message and bignum sizes remain part of the wider proportional-cost audit;
//! a descriptor charge cannot interrupt an already-running primitive.
//!
//! ## RSA padding
//!
//! `public_encrypt/4` and `private_decrypt/4`: `{rsa_padding, rsa_pkcs1_padding}`
//! (default PKCS1v1.5) or `{rsa_padding, rsa_pkcs1_oaep_padding}` (OAEP). The
//! OAEP digest is SHA-1, matching OTP's default (`rsa_oaep_md = NULL` maps to
//! OpenSSL SHA-1); only `{rsa_oaep_md, sha}` / `{rsa_mgf1_md, sha}` are accepted.
//!
//! `sign/4` and `verify/5`: PKCS1v1.5.
//!
//! ## ECDSA curves
//!
//! Curves wired via the RustCrypto 0.13 stack: the NIST prime curves
//! `secp256r1` / `prime256v1` (`p256`), `secp384r1` (`p384`), and `secp521r1`
//! (`p521`), plus the Koblitz curve `secp256k1` (`k256`). The digest is
//! independent of the curve (OTP pairs any built digest with any curve); the
//! canonical NIST pairings are sha256 / sha384 / sha512.
//! In the default (pure-Rust) build the brainpool and binary (`sect*`/`c2*`)
//! families stay an honest `notsup`: no production pure-Rust backend exists (the
//! RustCrypto `bp256`/`bp384` brainpool crates are `wip-arithmetic-do-not-use`,
//! and the GF(2^m) binary curves are unimplemented in pure Rust). The optional
//! `c-openssl` backend (`src/backend.rs`) closes the full brainpool set
//! (P160..P512 r1|t1) and the binary curves; these arms below route to it and
//! keep the honest `notsup`/`badarg` classification when it is off.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use num_bigint::{BigUint, Sign};
use num_traits::Zero;

use crate::cipher::{crypto_atom, crypto_nif_error, proper_list, with_crypto_error_context};
use crate::hash::{atom_badarg, atom_notsup, digest_fixed, flatten_iodata};

// ---------------------------------------------------------------------------
// key_integer() helpers
// ---------------------------------------------------------------------------

pub(crate) fn key_integer_to_biguint(t: &Term) -> Result<BigUint, Exception> {
    KeyIntegerRef::parse(t).map(KeyIntegerRef::to_biguint)
}

/// A validated, borrowed view of OTP's `key_integer()` representation.
///
/// Keeping validation separate from backend ownership lets non-negative
/// integer terms avoid a `BigInt -> bytes -> BigUint` round trip. Negative
/// integers deliberately take that route: OTP's `crypto.erl` wrapper encodes
/// them as minimal signed two's-complement bytes before its unsigned OpenSSL
/// backend sees them.
#[derive(Clone, Copy)]
enum KeyIntegerRef<'a> {
    Binary(&'a [u8]),
    Small(i64),
    Big(&'a num_bigint::BigInt),
}

impl<'a> KeyIntegerRef<'a> {
    fn parse(term: &'a Term) -> Result<Self, Exception> {
        match term.view() {
            ReprView::Binary(bytes) => Ok(Self::Binary(bytes)),
            ReprView::Int(value) => Ok(Self::Small(value)),
            ReprView::BigInt(value) => Ok(Self::Big(value)),
            _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    fn parse_integer(term: &'a Term) -> Option<Self> {
        match term.view() {
            ReprView::Int(value) => Some(Self::Small(value)),
            ReprView::BigInt(value) => Some(Self::Big(value)),
            _ => None,
        }
    }

    fn parse_binary(term: &'a Term) -> Option<Self> {
        match term.view() {
            ReprView::Binary(bytes) => Some(Self::Binary(bytes)),
            _ => None,
        }
    }

    fn to_biguint(self) -> BigUint {
        match self {
            Self::Binary(bytes) => BigUint::from_bytes_be(bytes),
            Self::Small(value) if value >= 0 => BigUint::from(value as u64),
            Self::Small(value) => {
                BigUint::from_bytes_be(&num_bigint::BigInt::from(value).to_signed_bytes_be())
            }
            Self::Big(value) if value.sign() != Sign::Minus => value
                .to_biguint()
                .expect("non-negative BigInt has an unsigned magnitude"),
            Self::Big(value) => BigUint::from_bytes_be(&value.to_signed_bytes_be()),
        }
    }

    fn to_rsa_biguint(self) -> rsa::BigUint {
        match self {
            Self::Binary(bytes) => rsa::BigUint::from_bytes_be(bytes),
            Self::Small(value) if value >= 0 => rsa::BigUint::from(value as u64),
            Self::Small(value) => {
                rsa::BigUint::from_bytes_be(&num_bigint::BigInt::from(value).to_signed_bytes_be())
            }
            // The workspace enables rsa's native 64-bit digits. Collecting the
            // borrowed magnitude directly into its SmallVec creates only the
            // destination bignum, with no byte or num-bigint intermediate.
            Self::Big(value) if value.sign() != Sign::Minus => {
                rsa::BigUint::new_native(value.iter_u64_digits().collect())
            }
            Self::Big(value) => rsa::BigUint::from_bytes_be(&value.to_signed_bytes_be()),
        }
    }
}

/// Apply OTP's `map_ensure_int_as_bin/1` wrapper rule to a key-component list.
///
/// An integer first element makes OTP convert every list member through
/// `int_to_bin/1`; a later non-integer consequently raises `badarith`. A
/// non-integer first element leaves the list untouched and the native backend
/// requires the consumed components to be binaries, raising `badarg`
/// otherwise. The wrapper traverses the complete integer-headed list even
/// when a backend consumes only a prefix.
fn wrapped_key_integer_refs<'a>(
    items: &'a [Term],
    required: usize,
) -> Result<Vec<KeyIntegerRef<'a>>, Exception> {
    if items.len() < required {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let first = items
        .first()
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
    let integer_headed = KeyIntegerRef::parse_integer(first).is_some();
    if integer_headed {
        let refs = items
            .iter()
            .map(KeyIntegerRef::parse_integer)
            .collect::<Option<Vec<_>>>()
            .ok_or_else(Exception::badarith_no_interner)?;
        Ok(refs.into_iter().take(required).collect())
    } else {
        items
            .iter()
            .take(required)
            .map(|term| {
                KeyIntegerRef::parse_binary(term)
                    .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))
            })
            .collect()
    }
}

pub(crate) fn wrapped_key_integer_list_to_biguints(
    items: &[Term],
    required: usize,
) -> Result<Vec<BigUint>, Exception> {
    wrapped_key_integer_refs(items, required)
        .map(|refs| refs.into_iter().map(KeyIntegerRef::to_biguint).collect())
}

fn biguint_to_term(n: &BigUint) -> Term {
    let bytes = n.to_bytes_be();
    Term::binary(bytes)
}

// ---------------------------------------------------------------------------
// List helpers
// ---------------------------------------------------------------------------

fn collect_list(t: &Term) -> Result<Vec<Term>, Exception> {
    let mut out = Vec::new();
    let mut cursor = t;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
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
/// (`num-bigint-dig`) through their common little-endian limb representation.
pub(crate) fn to_rsa_biguint(n: &BigUint) -> rsa::BigUint {
    rsa::BigUint::new_native(n.iter_u64_digits().collect())
}

#[cfg(test)]
fn key_integer_to_rsa_biguint(term: &Term) -> Result<rsa::BigUint, Exception> {
    KeyIntegerRef::parse(term).map(KeyIntegerRef::to_rsa_biguint)
}

fn parse_rsa_public_key(key_list: &Term) -> Result<rsa::RsaPublicKey, Exception> {
    let items = collect_list(key_list)?;
    let mut components = wrapped_key_integer_refs(&items, 2)?.into_iter();
    let e = components
        .next()
        .expect("two RSA public components were required")
        .to_rsa_biguint();
    let n = components
        .next()
        .expect("two RSA public components were required")
        .to_rsa_biguint();
    rsa::RsaPublicKey::new(n, e).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))
}

fn parse_rsa_private_key(key_list: &Term) -> Result<rsa::RsaPrivateKey, Exception> {
    let items = collect_list(key_list)?;
    let required = if items.len() >= 5 { 5 } else { 3 };
    let mut components = wrapped_key_integer_refs(&items, required)?
        .into_iter()
        .map(KeyIntegerRef::to_rsa_biguint);
    let e = components
        .next()
        .expect("three RSA private components were required");
    let n = components
        .next()
        .expect("three RSA private components were required");
    let d = components
        .next()
        .expect("three RSA private components were required");
    let primes = if required == 5 {
        vec![
            components
                .next()
                .expect("five RSA private components were required"),
            components
                .next()
                .expect("five RSA private components were required"),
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

/// `crypto:mod_pow(Base, Exponent, Modulus) -> binary()`
///
/// Computes `Base^Exponent mod Modulus`, big-endian binary.
///
/// **Zero modulus raises `error:badarg`.** Probed live against OTP 29.0.1:
/// `crypto:mod_pow(4, 13, 0)` raises `error:badarg` (OpenSSL `BN_mod_exp` rejects
/// a zero modulus; the failure surfaces as the `mod_exp_nif` bad argument). An
/// earlier DREAM version returned the atom `error` here -- a BEAM-compat
/// divergence, now fixed.
///
/// **A zero result encodes as `<<>>`, not `<<0>>`.** OTP returns the minimal
/// big-endian encoding of the result, and the empty binary is the encoding of
/// zero (probed: `crypto:mod_pow(6, 2, 9) =:= <<>>` and `mod_pow(5, 3, 1) =:=
/// <<>>`). `num_bigint::BigUint::to_bytes_be()` yields `[0]` for zero, so the
/// zero case is special-cased to the empty binary to match OTP byte-for-byte.
///
/// OTP source: `lib/crypto/src/crypto.erl:mod_pow/3` -> `mod_exp_nif/4`.
/// Backend: `num-bigint::BigUint::modpow`.
/// # Errors
///
/// Raises `error:badarg` when the modulus is zero, or when any argument is
/// neither an integer nor a big-endian binary.
#[dreamvm_bif_macro::bif(module = "crypto", name = "mod_pow", arity = 3, cost = 50)]
pub fn bif_mod_pow_3(base: Term, exponent: Term, modulus: Term) -> Result<Term, Exception> {
    let b = term_to_biguint(&base)?;
    let e = term_to_biguint(&exponent)?;
    let m = term_to_biguint(&modulus)?;

    // OTP/OpenSSL reject a zero modulus with badarg (mod_exp_nif bad argument).
    if m.is_zero() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let result = b.modpow(&e, &m);
    // OTP encodes the result as the minimal big-endian binary; zero is `<<>>`,
    // not `<<0>>` (num-bigint would give `[0]` for zero).
    if result.is_zero() {
        return Ok(Term::binary(Vec::new()));
    }
    Ok(biguint_to_term(&result))
}

/// `crypto:bytes_to_integer(Bin | undefined) -> integer() | undefined`
///
/// Interpret a binary as a big-endian *unsigned* integer. OTP:
/// `lib/crypto/src/crypto.erl:4486` -- `bin_to_int(Bin)` does
/// `<<Integer:bit_size(Bin)/integer>> = Bin`, i.e. the whole binary read as one
/// big-endian unsigned integer. This is a pure Erlang helper (not a NIF), but
/// DREAM serves the `crypto` module's surface as BIFs, so it must be wired
/// explicitly. `ssh_transport:compute_key/4`
/// (`lib/ssh/src/ssh_transport.erl`) calls this to turn the raw ECDH shared
/// secret into the kex integer `K`; without it the SSH key exchange fails with
/// `error:undef`.
///
/// Returns `undefined` unchanged because OTP uses it for absent optional key
/// material. A binary returns a small integer when the value fits, else a
/// bignum (DREAM's `bigint_or_int` normalisation, matching OTP's small/big
/// representation).
///
/// # Errors
///
/// Raises `error:function_clause` when the argument is neither a binary nor
/// the atom `undefined`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "bytes_to_integer", arity = 1, cost = 5)]
pub fn bif_bytes_to_integer_1(bin: Term) -> Result<Term, Exception> {
    let bytes = match bin.view() {
        ReprView::Binary(b) => b.to_vec(),
        ReprView::Atom(atom) if atom.atom().as_str() == "undefined" => return Ok(bin),
        _ => {
            return Err(
                Exception::function_clause_no_interner().with_synthetic_top_frame(
                    crypto_atom("crypto"),
                    crypto_atom("bin_to_int"),
                    proper_list([bin.clone()]),
                ),
            );
        }
    };
    // Big-endian unsigned: an empty binary is 0 (OTP `<<>>` -> 0).
    let n = num_bigint::BigInt::from_bytes_be(Sign::Plus, &bytes);
    Ok(Term::bigint_or_int(n))
}

#[cfg(test)]
mod bytes_to_integer_tests {
    use super::*;
    use erly_symbols::Atom;

    /// `crypto:bytes_to_integer(<<1,2,3,4>>) =:= 16909060` (OTP 29 differential).
    /// Big-endian unsigned: 0x01020304.
    #[test]
    fn bytes_to_integer_big_endian_unsigned() {
        let out = bif_bytes_to_integer_1_inner(Term::binary(vec![1, 2, 3, 4])).expect("ok");
        assert!(
            matches!(out.view(), ReprView::Int(16_909_060)),
            "0x01020304 == 16909060, got {out:?}"
        );
    }

    /// A 32-byte secret (the ssh ECDH shared-secret width) yields a bignum equal
    /// to the big-endian unsigned interpretation; the high bit set must stay
    /// positive (unsigned), never a negative two's-complement value.
    #[test]
    fn bytes_to_integer_full_width_is_unsigned() {
        let mut secret = vec![0xFFu8; 32];
        secret[31] = 0x01;
        let out = bif_bytes_to_integer_1_inner(Term::binary(secret.clone())).expect("ok");
        let expect = num_bigint::BigInt::from_bytes_be(Sign::Plus, &secret);
        let got = match out.view() {
            ReprView::BigInt(b) => b.clone(),
            ReprView::Int(n) => num_bigint::BigInt::from(n),
            other => panic!("expected integer, got {other:?}"),
        };
        assert_eq!(got, expect);
        assert!(got.sign() != Sign::Minus, "unsigned: never negative");
    }

    /// Empty binary -> 0 (OTP `<<>>` reads as a zero-bit integer = 0).
    #[test]
    fn bytes_to_integer_empty_is_zero() {
        let out = bif_bytes_to_integer_1_inner(Term::binary(Vec::new())).expect("ok");
        assert!(matches!(out.view(), ReprView::Int(0)), "got {out:?}");
    }

    #[test]
    fn bytes_to_integer_preserves_undefined() {
        let undefined = Term::atom(Atom::from_utf8(b"undefined").expect("valid atom"));
        assert_eq!(
            bif_bytes_to_integer_1_inner(undefined.clone()).expect("undefined is accepted"),
            undefined
        );
    }
}

fn term_to_biguint(t: &Term) -> Result<BigUint, Exception> {
    key_integer_to_biguint(t)
}

// ---------------------------------------------------------------------------
// BIF: public_encrypt/4
// ---------------------------------------------------------------------------

/// `crypto:public_encrypt(rsa, PlainText, PublicKey, Options) -> CipherText`
///
/// RSA encryption with the public key. Padding (from `Options`):
/// - `rsa_pkcs1_padding` (default) -- PKCS#1 v1.5.
/// - `rsa_pkcs1_oaep_padding` -- OAEP. The OAEP digest defaults to SHA-1
///   (OTP/OpenSSL `rsa_oaep_md = NULL`) and is overridable via `{rsa_oaep_md,
///   Md}` to any built digest; `{rsa_mgf1_md, Md}` overrides the MGF1 digest
///   (defaulting to the OAEP digest), and `{rsa_oaep_label, Bin}` sets the OAEP
///   label. All cross-verified against OTP 29.0.1.
/// - `rsa_no_padding` -- the raw RSA primitive (`PlainText^e mod n`), no
///   padding. `PlainText` must be exactly the modulus-octet length and numerically
///   below the modulus, matching OpenSSL `RSA_NO_PADDING`.
///
/// OTP source: `lib/crypto/src/crypto.erl:public_encrypt/4`,
///             `lib/crypto/c_src/pkey.c:get_pkey_crypt_options`.
///
/// # Errors
///
/// Raises OTP's structured `pkey.c` `badarg` when the algorithm atom is not
/// `rsa`, and `error:badarg` when the data
/// is not a binary, when the public key is not `[E, N]` of binaries, when the option list is
/// malformed or names an option this direction does not accept, or when the
/// RSA operation itself rejects the input (a wrong-length `rsa_no_padding`
/// block, a padding check that does not verify). Raises `error:notsup` for a
/// padding mode this direction cannot express.
#[dreamvm_bif_macro::bif(module = "crypto", name = "public_encrypt", arity = 4, cost = 100)]
pub fn bif_public_encrypt_4(
    alg: Term,
    plaintext: Term,
    public_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg, &plaintext, &public_key, &options, false, true)?;
    let pt = flatten_iodata(&plaintext)?;
    let pub_key = parse_rsa_public_key(&public_key)?;
    let padding = parse_rsa_padding(&options)?;

    use rand::rngs::OsRng;

    let ct = match padding {
        RsaPadding::Pkcs1 => {
            use rsa::pkcs1v15::EncryptingKey;
            use rsa::traits::RandomizedEncryptor;
            EncryptingKey::new(pub_key)
                .encrypt_with_rng(&mut OsRng, &pt)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::Oaep(params) => {
            let oaep = params.build()?;
            pub_key
                .encrypt(&mut OsRng, oaep, &pt)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::NoPadding => rsa_no_padding_public_op(&pub_key, &pt)?,
    };

    Ok(Term::binary(ct))
}

// ---------------------------------------------------------------------------
// BIF: private_decrypt/4
// ---------------------------------------------------------------------------

/// `crypto:private_decrypt(rsa, CipherText, PrivateKey, Options) -> PlainText`
///
/// The inverse of `public_encrypt/4`; the `Options` padding surface is the same
/// (`rsa_pkcs1_padding`, `rsa_pkcs1_oaep_padding` with `{rsa_oaep_md, _}` /
/// `{rsa_mgf1_md, _}` / `{rsa_oaep_label, _}`, and `rsa_no_padding`).
///
/// OTP source: `lib/crypto/src/crypto.erl:private_decrypt/4`.
///
/// # Errors
///
/// Raises OTP's structured `pkey.c` `badarg` when the algorithm atom is not
/// `rsa`, and `error:badarg` when the data
/// is not a binary, when the private key is not a supported RSA key list, when the option list is
/// malformed or names an option this direction does not accept, or when the
/// RSA operation itself rejects the input (a wrong-length `rsa_no_padding`
/// block, a padding check that does not verify). Raises `error:notsup` for a
/// padding mode this direction cannot express.
#[dreamvm_bif_macro::bif(module = "crypto", name = "private_decrypt", arity = 4, cost = 100)]
pub fn bif_private_decrypt_4(
    alg: Term,
    ciphertext: Term,
    private_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg, &ciphertext, &private_key, &options, true, false)?;
    let ct = flatten_iodata(&ciphertext)?;
    let priv_key = parse_rsa_private_key(&private_key)?;
    let padding = parse_rsa_padding(&options)?;

    let pt = match padding {
        RsaPadding::Pkcs1 => {
            use rand::rngs::OsRng;
            use rsa::pkcs1v15::DecryptingKey;
            use rsa::traits::RandomizedDecryptor;
            DecryptingKey::new(priv_key)
                .decrypt_with_rng(&mut OsRng, &ct)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::Oaep(params) => {
            let oaep = params.build()?;
            priv_key
                .decrypt(oaep, &ct)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        RsaPadding::NoPadding => rsa_no_padding_private_op(&priv_key, &ct)?,
    };

    Ok(Term::binary(pt))
}

// ---------------------------------------------------------------------------
// BIF: private_encrypt/4
// ---------------------------------------------------------------------------

/// `crypto:private_encrypt(rsa, PlainText, PrivateKey, Options) -> CipherText`
///
/// The legacy RSA "sign with the private key" primitive: pad `PlainText` with
/// PKCS#1 v1.5 block type 1 (`0x00 0x01 0xFF..0xFF 0x00 || M`) then apply the
/// raw RSA private operation (`M^d mod n`). This is distinct from `sign/4`:
/// `sign/4` hashes first and prepends a DigestInfo prefix, whereas
/// `private_encrypt/4` signs the message bytes directly with no prefix.
///
/// Backend: `RsaPrivateKey::sign(Pkcs1v15Sign::new_unprefixed(), M)` -- the
/// `rsa` crate's unprefixed PKCS#1 v1.5 signer pads with block type 1 over the
/// raw bytes (empty prefix) and runs `M^d mod n`, byte-for-byte matching
/// OpenSSL's `RSA_private_encrypt(..., RSA_PKCS1_PADDING)` that OTP reaches via
/// `EVP_PKEY_sign` with no signature digest.
///
/// OTP source: `lib/crypto/src/crypto.erl:private_encrypt/4`,
///             `lib/crypto/c_src/pkey.c:pkey_crypt_nif` (is_private + is_encrypt
///             -> `EVP_PKEY_sign` -> `RSA_private_encrypt`, `RSA_PKCS1_PADDING`).
///
/// # Errors
///
/// Raises OTP's structured `pkey.c` `badarg` when the algorithm atom is not
/// `rsa`, and `error:badarg` when the data
/// is not a binary, when the private key is not a supported RSA key list, when the option list is
/// malformed or names an option this direction does not accept, or when the
/// RSA operation itself rejects the input (a wrong-length `rsa_no_padding`
/// block, a padding check that does not verify). Raises `error:notsup` for a
/// padding mode this direction cannot express.
#[dreamvm_bif_macro::bif(module = "crypto", name = "private_encrypt", arity = 4, cost = 100)]
pub fn bif_private_encrypt_4(
    alg: Term,
    plaintext: Term,
    private_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg, &plaintext, &private_key, &options, true, true)?;
    let pt = flatten_iodata(&plaintext)?;
    let priv_key = parse_rsa_private_key(&private_key)?;

    let ct = match parse_rsa_legacy_padding(&options)? {
        LegacyPadding::Pkcs1 => {
            use rsa::Pkcs1v15Sign;
            // Unprefixed PKCS#1 v1.5: block type 1 over the raw message bytes,
            // then M^d mod n. No DigestInfo prefix (that is `sign/4`'s job).
            priv_key
                .sign(Pkcs1v15Sign::new_unprefixed(), &pt)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
        }
        // Raw RSA private op (`M^d mod n`), no padding. OTP: probed live against
        // OTP 29.0.1, `private_encrypt(rsa, Block256, Key, [{rsa_padding,
        // rsa_no_padding}])` returns the 256-byte raw block.
        LegacyPadding::NoPadding => rsa_no_padding_private_op(&priv_key, &pt)?,
    };

    Ok(Term::binary(ct))
}

// ---------------------------------------------------------------------------
// BIF: public_decrypt/4
// ---------------------------------------------------------------------------

/// `crypto:public_decrypt(rsa, CipherText, PublicKey, Options) -> PlainText`
///
/// Inverts `private_encrypt/4`: apply the raw RSA public operation
/// (`C^e mod n`) to recover the PKCS#1 v1.5 block-type-1 padded message, then
/// strip the padding (`0x00 0x01 0xFF..0xFF 0x00 || M`) and return `M`.
///
/// The `rsa` crate's public PKCS#1 v1.5 surface only *verifies* (compares to a
/// known message) and never returns the recovered bytes, so this performs the
/// modular exponentiation directly via `BigUint::modpow` -- the same primitive
/// the PSS auto-salt verifier (`rsa_pss_verify_auto_salt`) already uses -- and
/// unpads block type 1 by hand.
///
/// OTP source: `lib/crypto/src/crypto.erl:public_decrypt/4`,
///             `lib/crypto/c_src/pkey.c:pkey_crypt_nif` (!is_private +
///             !is_encrypt -> `EVP_PKEY_verify_recover` -> `RSA_public_decrypt`,
///             `RSA_PKCS1_PADDING`).
///
/// # Errors
///
/// Raises OTP's structured `pkey.c` `badarg` when the algorithm atom is not
/// `rsa`, and `error:badarg` when the data
/// is not a binary, when the public key is not `[E, N]` of binaries, when the option list is
/// malformed or names an option this direction does not accept, or when the
/// RSA operation itself rejects the input (a wrong-length `rsa_no_padding`
/// block, a padding check that does not verify). Raises `error:notsup` for a
/// padding mode this direction cannot express.
#[dreamvm_bif_macro::bif(module = "crypto", name = "public_decrypt", arity = 4, cost = 100)]
pub fn bif_public_decrypt_4(
    alg: Term,
    ciphertext: Term,
    public_key: Term,
    options: Term,
) -> Result<Term, Exception> {
    require_rsa_alg(&alg, &ciphertext, &public_key, &options, false, false)?;
    let ct = flatten_iodata(&ciphertext)?;
    let pub_key = parse_rsa_public_key(&public_key)?;

    let pt = match parse_rsa_legacy_padding(&options)? {
        LegacyPadding::Pkcs1 => rsa_public_decrypt_type1(&pub_key, &ct)?,
        // Raw RSA public op (`C^e mod n`), no padding -- the inverse of
        // `private_encrypt/4` with `rsa_no_padding`.
        LegacyPadding::NoPadding => rsa_no_padding_public_op(&pub_key, &ct)?,
    };
    Ok(Term::binary(pt))
}

/// Recover the message from an RSA PKCS#1 v1.5 block-type-1 signature block
/// using the public key: `EM = C^e mod n`, then strip `0x00 0x01 PS 0x00 || M`.
///
/// `PS` is a run of `0xFF` octets at least 8 bytes long (RFC 8017 sec 9.2).
/// Any structural deviation is `badarg`, matching OpenSSL's
/// `RSA_public_decrypt` rejecting a malformed block.
fn rsa_public_decrypt_type1(
    pub_key: &rsa::RsaPublicKey,
    ciphertext: &[u8],
) -> Result<Vec<u8>, Exception> {
    use rsa::traits::PublicKeyParts;

    let k = pub_key.size(); // modulus length in bytes
    if ciphertext.len() != k {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    // RSA public operation: m = C^e mod n. Reject C >= n (out of range).
    let c_int = rsa::BigUint::from_bytes_be(ciphertext);
    if &c_int >= pub_key.n() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let m_int = c_int.modpow(pub_key.e(), pub_key.n());

    // Left-pad the recovered integer to exactly k bytes (big-endian).
    let m_bytes = m_int.to_bytes_be();
    if m_bytes.len() > k {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let mut em = vec![0u8; k];
    em[k - m_bytes.len()..].copy_from_slice(&m_bytes);

    // EM = 0x00 || 0x01 || PS (0xFF*, >= 8) || 0x00 || M.
    if k < 11 || em[0] != 0x00 || em[1] != 0x01 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    // Scan the 0xFF padding string; it must terminate at a 0x00 separator.
    let mut i = 2;
    while i < k && em[i] == 0xFF {
        i += 1;
    }
    // Require at least 8 padding bytes and a 0x00 terminator at em[i].
    if i < 2 + 8 || i >= k || em[i] != 0x00 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    Ok(em[i + 1..].to_vec())
}

/// Padding for the legacy `private_encrypt/4` / `public_decrypt/4` pair (the
/// RSA sign / verify_recover direction).
enum LegacyPadding {
    /// PKCS#1 v1.5 block type 1 (the default).
    Pkcs1,
    /// Raw RSA primitive, no padding (`rsa_no_padding`).
    NoPadding,
}

/// Parse the `Options` proplist for the legacy `private_encrypt/4` /
/// `public_decrypt/4` pair (the sign / verify_recover direction).
///
/// `{rsa_padding, rsa_pkcs1_padding}` (the default) and `{rsa_padding,
/// rsa_no_padding}` are wired. Unlike the encryption direction, OAEP is not a
/// valid padding for sign / verify_recover (OpenSSL errors), so it is rejected
/// as `notsup` rather than silently mis-padded; the OAEP md / mgf1 / label
/// options likewise have no meaning here and raise `badarg` (an unknown option
/// for this direction). A malformed option list is `badarg`.
///
/// OTP source: `lib/crypto/c_src/pkey.c:get_pkey_crypt_options`.
fn parse_rsa_legacy_padding(options: &Term) -> Result<LegacyPadding, Exception> {
    let mut padding = LegacyPadding::Pkcs1;
    let mut cursor = options;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let ReprView::Tuple(pair) = head.view() else {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                if pair.len() != 2 {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                }
                let ReprView::Atom(k) = pair[0].view() else {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                match k.atom().as_str() {
                    "rsa_padding" | "rsa_pad" => {
                        let ReprView::Atom(v) = pair[1].view() else {
                            return Err(Exception::error(Term::atom(atom_badarg().clone())));
                        };
                        match v.atom().as_str() {
                            "rsa_pkcs1_padding" => padding = LegacyPadding::Pkcs1,
                            "rsa_no_padding" => padding = LegacyPadding::NoPadding,
                            // OAEP / x931 / sslv23 are not valid for the
                            // sign/verify_recover direction; reject loudly.
                            _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
                        }
                    }
                    // No other option key is meaningful for this direction.
                    _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                }
                cursor = tail;
            }
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }
    Ok(padding)
}

// ---------------------------------------------------------------------------
// RSA helpers
// ---------------------------------------------------------------------------

fn require_rsa_alg(
    alg: &Term,
    text: &Term,
    key: &Term,
    options: &Term,
    is_private: bool,
    is_encrypt: bool,
) -> Result<(), Exception> {
    match alg.view() {
        ReprView::Atom(a) if a.atom().as_str() == "rsa" => Ok(()),
        _ => Err(pkey_error_at(
            "badarg",
            244,
            "Bad algorithm",
            "pkey_crypt",
            vec![
                alg.clone(),
                text.clone(),
                key.clone(),
                options.clone(),
                bool_atom(is_private),
                bool_atom(is_encrypt),
            ],
            Some(1),
        )),
    }
}

fn pkey_error_at(
    id: &str,
    line: i64,
    message: &str,
    function: &str,
    args: Vec<Term>,
    erl_arg_num: Option<i64>,
) -> Exception {
    with_crypto_error_context(
        crypto_nif_error("pkey.c", id, line, message),
        args.clone(),
        erl_arg_num,
    )
    .with_synthetic_top_frame(
        crypto_atom("crypto"),
        crypto_atom(function),
        proper_list(args),
    )
}

fn validate_pkey_algorithm(
    algorithm: &Term,
    function: &str,
    args: Vec<Term>,
) -> Result<String, Exception> {
    let algorithm = match algorithm.view() {
        ReprView::Atom(value) => value.atom().as_str().to_string(),
        _ => {
            return Err(pkey_error_at(
                "error",
                616,
                "Can't create PKEY_CTX from name",
                function,
                args,
                Some(1),
            ));
        }
    };
    if matches!(
        algorithm.as_str(),
        "rsa" | "ecdsa" | "dss" | "eddsa" | "mldsa44" | "mldsa65" | "mldsa87"
    ) {
        Ok(algorithm)
    } else {
        Err(pkey_error_at(
            "error",
            616,
            "Can't create PKEY_CTX from name",
            function,
            args,
            Some(1),
        ))
    }
}

fn validate_pkey_digest(
    algorithm: &str,
    digest_type: &Term,
    function: &str,
    args: Vec<Term>,
) -> Result<(), Exception> {
    if matches!(algorithm, "eddsa" | "mldsa44" | "mldsa65" | "mldsa87") {
        return Ok(());
    }
    let valid = matches!(digest_type.view(), ReprView::Atom(value)
        if value.atom().as_str() == "none"
            || digest_fixed(value.atom().as_str(), &[]).is_some());
    if valid {
        Ok(())
    } else {
        Err(pkey_error_at(
            "badarg",
            278,
            "Bad digest type",
            function,
            args,
            Some(2),
        ))
    }
}

enum RsaPadding {
    Pkcs1,
    Oaep(OaepParams),
    NoPadding,
}

/// The resolved OAEP parameters from the `Options` proplist.
///
/// `oaep_md` defaults to SHA-1 (OTP/OpenSSL `rsa_oaep_md = NULL`); `mgf1_md`
/// defaults to `oaep_md` (OpenSSL: the MGF1 hash defaults to the OAEP hash);
/// `label` defaults to the empty label.
struct OaepParams {
    /// The OAEP digest atom name (e.g. `"sha"`, `"sha256"`).
    oaep_md: String,
    /// The MGF1 digest atom name; equals `oaep_md` unless overridden.
    mgf1_md: String,
    /// The OAEP label bytes (empty by default).
    label: Vec<u8>,
}

impl OaepParams {
    /// Build the `rsa::Oaep` padding scheme for the resolved digests + label.
    ///
    /// The `rsa` crate's `Oaep` struct carries the OAEP digest, the MGF1 digest,
    /// and an optional label as type-erased `DynDigest` / `Option<String>`. OTP
    /// accepts an arbitrary *binary* label; the `rsa` crate stores it as a
    /// `String` and consumes it as `label.as_bytes()`, so any UTF-8-representable
    /// label round-trips byte-for-byte. A non-UTF-8 label cannot be represented
    /// by this backend and raises `notsup` (a loud backend gap, never a silent
    /// wrong answer); ASCII labels -- the overwhelming common case -- are exact.
    fn build(&self) -> Result<rsa::Oaep, Exception> {
        let label = if self.label.is_empty() {
            None
        } else {
            match String::from_utf8(self.label.clone()) {
                Ok(s) => Some(s),
                // The rsa crate's label is `Option<String>`; a non-UTF-8 binary
                // label cannot be represented. Honest notsup, not a wrong answer.
                Err(_) => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
            }
        };
        Ok(rsa::Oaep {
            digest: oaep_dyn_digest(&self.oaep_md)?,
            mgf_digest: oaep_dyn_digest(&self.mgf1_md)?,
            label,
        })
    }
}

/// Build a boxed `DynDigest` for a named OTP digest atom, for OAEP's OAEP-hash
/// and MGF1-hash slots.
///
/// OTP 29.0.1 (OpenSSL 3, `HAVE_RSA_OAEP_MD` / `HAVE_RSA_MGF1_MD` defined)
/// accepts any built digest for `rsa_oaep_md` / `rsa_mgf1_md` -- probed live:
/// `sha`, `sha224`, `sha256`, `sha384`, `sha512`, `sha3_*`, `blake2b/s`, `md5`,
/// `ripemd160` all round-trip. We back the full set DREAM already depends on. An
/// unrecognised digest atom raises `badarg` "Bad digest type"
/// (`lib/crypto/c_src/pkey.c:278`, via `get_pkey_digest_type`), matching OTP.
fn oaep_dyn_digest(name: &str) -> Result<Box<dyn digest::DynDigest + Send + Sync>, Exception> {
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
        // Unknown digest atom -> "Bad digest type" badarg, as in OTP.
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    })
}

/// Parse the RSA `Options` proplist for `public_encrypt/4` / `private_decrypt/4`.
///
/// OTP defaults `rsa_padding` to `rsa_pkcs1_padding`. Supported paddings
/// (cross-verified against OTP 29.0.1):
/// - `rsa_pkcs1_padding` (default) -> PKCS#1 v1.5.
/// - `rsa_pkcs1_oaep_padding` -> OAEP. `rsa_oaep_md` defaults to SHA-1
///   (`rsa_oaep_md = NULL` -> OpenSSL SHA-1) and accepts any built digest;
///   `rsa_mgf1_md` defaults to the OAEP digest and accepts any built digest;
///   `rsa_oaep_label` sets the label binary.
/// - `rsa_no_padding` -> raw RSA primitive.
///
/// Not wired for encryption (honest `notsup`): `rsa_x931_padding`,
/// `rsa_sslv23_padding`. OTP itself errors on X9.31 in the crypt direction in
/// the pinned build; X9.31 signatures are handled separately. SSLv23 is a
/// legacy SSLv2 rollback padding with no DREAM consumer.
///
/// OTP source: `lib/crypto/c_src/pkey.c:1173-1290` (`get_pkey_crypt_options`).
fn parse_rsa_padding(options: &Term) -> Result<RsaPadding, Exception> {
    let mut is_oaep = false;
    let mut is_no_padding = false;
    let mut oaep_md: Option<String> = None;
    let mut mgf1_md: Option<String> = None;
    let mut label: Vec<u8> = Vec::new();

    let mut cursor = options;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let ReprView::Tuple(pair) = head.view() else {
                    // OTP requires every option to be a 2-tuple ("Expect only
                    // two-tuples in the list").
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                if pair.len() != 2 {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                }
                let ReprView::Atom(k) = pair[0].view() else {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                match k.atom().as_str() {
                    "rsa_padding" | "rsa_pad" => {
                        let ReprView::Atom(v) = pair[1].view() else {
                            return Err(Exception::error(Term::atom(atom_badarg().clone())));
                        };
                        match v.atom().as_str() {
                            "rsa_pkcs1_padding" => {}
                            "rsa_pkcs1_oaep_padding" => is_oaep = true,
                            "rsa_no_padding" => is_no_padding = true,
                            // x931 / sslv23 not wired; notsup rather than a
                            // silently mis-padded ciphertext.
                            "rsa_x931_padding" | "rsa_sslv23_padding" => {
                                return Err(Exception::error(Term::atom(atom_notsup().clone())));
                            }
                            // Any other atom is a bad padding type (OTP badarg).
                            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                        }
                    }
                    "rsa_oaep_md" => oaep_md = Some(parse_md_atom(&pair[1])?),
                    "rsa_mgf1_md" => mgf1_md = Some(parse_md_atom(&pair[1])?),
                    "rsa_oaep_label" => match pair[1].view() {
                        ReprView::Binary(b) => label = b.to_vec(),
                        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                    },
                    // Unknown option key -> OTP badarg "Unknown option".
                    _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                }
                cursor = tail;
            }
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    if is_no_padding {
        return Ok(RsaPadding::NoPadding);
    }
    if is_oaep {
        // oaep_md defaults to SHA-1; mgf1_md defaults to oaep_md.
        let oaep_md = oaep_md.unwrap_or_else(|| "sha".to_string());
        let mgf1_md = mgf1_md.unwrap_or_else(|| oaep_md.clone());
        return Ok(RsaPadding::Oaep(OaepParams {
            oaep_md,
            mgf1_md,
            label,
        }));
    }
    // No padding option => PKCS#1 v1.5 (OTP default). A stray oaep_md/label
    // without OAEP padding is ignored, matching OTP (the option is recorded but
    // only consulted when rsa_padding selects OAEP).
    Ok(RsaPadding::Pkcs1)
}

/// Parse a digest-type atom argument to an `{rsa_oaep_md, _}` / `{rsa_mgf1_md, _}`
/// option, returning the atom name. A non-atom value is `badarg` (OTP: "Atom
/// expected as argument").
fn parse_md_atom(t: &Term) -> Result<String, Exception> {
    match t.view() {
        ReprView::Atom(a) => Ok(a.atom().as_str().to_string()),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// Raw RSA public-key primitive (`m^e mod n`) for `rsa_no_padding`.
///
/// OpenSSL `RSA_NO_PADDING` requires the input to be exactly the modulus-octet
/// length (`k = RSA_size`) and numerically below the modulus; OTP surfaces a
/// violation as an error from `pkey_crypt_nif`. We reject an over-length or
/// out-of-range input with `badarg` (DREAM's crypto convention for a bad input
/// the backend cannot process), the same shape `rsa_public_decrypt_type1` uses.
fn rsa_no_padding_public_op(
    pub_key: &rsa::RsaPublicKey,
    input: &[u8],
) -> Result<Vec<u8>, Exception> {
    use rsa::traits::PublicKeyParts;
    let k = pub_key.size();
    if input.len() != k {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let m = rsa::BigUint::from_bytes_be(input);
    if &m >= pub_key.n() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let c = m.modpow(pub_key.e(), pub_key.n());
    Ok(left_pad_be(&c.to_bytes_be(), k))
}

/// Raw RSA private-key primitive (`c^d mod n`) for `rsa_no_padding`.
fn rsa_no_padding_private_op(
    priv_key: &rsa::RsaPrivateKey,
    input: &[u8],
) -> Result<Vec<u8>, Exception> {
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};
    let k = priv_key.size();
    if input.len() != k {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let c = rsa::BigUint::from_bytes_be(input);
    if &c >= priv_key.n() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let m = c.modpow(priv_key.d(), priv_key.n());
    Ok(left_pad_be(&m.to_bytes_be(), k))
}

/// Left-pad a big-endian byte string to exactly `width` bytes with leading zeros.
/// `RSA_NO_PADDING` always returns a full modulus-octet-length block (OpenSSL
/// zero-pads the result), so a result with high zero bytes keeps its width.
fn left_pad_be(bytes: &[u8], width: usize) -> Vec<u8> {
    if bytes.len() >= width {
        return bytes.to_vec();
    }
    let mut out = vec![0u8; width - bytes.len()];
    out.extend_from_slice(bytes);
    out
}

// ---------------------------------------------------------------------------
// DSS / DSA (optional OpenSSL C backend, ADR 0026)
// ---------------------------------------------------------------------------

/// Big-endian bytes of the first `n` integer components of a DSA key list
/// (`[P, Q, G, X]` for sign, `[P, Q, G, Y]` for verify). `badarg` on a short or
/// non-integer list, matching OTP's "Couldn't get DSA key" bad-argument class.
fn dss_key_components(key: &Term, n: usize) -> Result<Vec<Vec<u8>>, Exception> {
    let items = collect_list(key)?;
    wrapped_key_integer_list_to_biguints(&items, n).map(|components| {
        components
            .into_iter()
            .map(|component| component.to_bytes_be())
            .collect()
    })
}

/// Validate a DSS digest type (matching OTP's "Bad digest type") and decompose
/// the `Data` argument into `(message_bytes, prehashed)`: `iodata()` hashes
/// under the digest, `{digest, H}` signs `H` raw.
fn dss_digest_and_input(
    digest_type: &Term,
    data: &Term,
) -> Result<(String, Vec<u8>, bool), Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    // OTP validates the digest type up front (a non-digest atom -> "Bad digest
    // type"). `digest_fixed(_, &[])` is `Some` exactly for the fixed-length
    // digests DSS accepts.
    if digest_fixed(&dt, &[]).is_none() {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let (msg, prehashed) = match get_sign_input(data)? {
        SignInput::Plaintext(m) => (m, false),
        SignInput::Prehashed(h) => (h, true),
    };
    Ok((dt, msg, prehashed))
}

/// `crypto:sign(dss, DigestType, Data, [P, Q, G, X])`. Digest-then-sign; the
/// exotic backend performs the DSA primitive. Default build: `notsup`.
fn dss_sign(digest_type: &Term, data: &Term, key: &Term) -> Result<Term, Exception> {
    let (dt, msg, prehashed) = dss_digest_and_input(digest_type, data)?;
    let c = dss_key_components(key, 4)?;
    let sig = crate::backend::dss_sign(&dt, &msg, prehashed, &c[0], &c[1], &c[2], &c[3])?;
    Ok(Term::binary(sig))
}

/// `crypto:verify(dss, DigestType, Data, Signature, [P, Q, G, Y])`.
fn dss_verify(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let (dt, msg, prehashed) = dss_digest_and_input(digest_type, data)?;
    let sig_bytes = flatten_iodata(signature)?;
    let c = dss_key_components(key, 4)?;
    crate::backend::dss_verify(&dt, &msg, prehashed, &sig_bytes, &c[0], &c[1], &c[2], &c[3])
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
/// - `ecdsa` + `sha512`: secp521r1 via `p521` crate.
///   (The digest is independent of the curve; the pairings above are canonical.)
///
/// Data may be `iodata()` (to be hashed internally) or `{digest, Binary}`
/// (pre-hashed; passed directly to the RSA primitive).
///
/// OTP source: `lib/crypto/src/crypto.erl:sign/4`
///
/// # Errors
///
/// Raises `error:badarg` when `Data` is neither `iodata()` nor `{digest, Bin}`,
/// when `DigestType` is not a digest atom `crypto` recognises, or when `Key` is
/// not the key-term shape the algorithm expects. Unknown algorithms retain
/// OTP's structured `pkey.c` provider error. Raises `error:notsup` for a known
/// algorithm this build does not carry (`dss` in the default build) or for an
/// algorithm / digest pairing the backend cannot sign.
#[dreamvm_bif_macro::bif(module = "crypto", name = "sign", arity = 4, cost = 100)]
pub fn bif_sign_4(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    key: Term,
) -> Result<Term, Exception> {
    let reported_args = vec![
        algorithm.clone(),
        digest_type.clone(),
        data.clone(),
        key.clone(),
        Term::nil(),
    ];
    let algo = validate_pkey_algorithm(&algorithm, "sign", reported_args.clone())?;
    validate_pkey_digest(&algo, &digest_type, "sign", reported_args)?;
    match algo.as_str() {
        "rsa" => rsa_sign(&digest_type, &data, &key),
        "ecdsa" => ecdsa_sign(&digest_type, &data, &key),
        "dss" => dss_sign(&digest_type, &data, &key),
        "eddsa" => eddsa_sign(&data, &key),
        "mldsa44" | "mldsa65" | "mldsa87" => {
            crate::mldsa::dispatch_sign(&algo, &mldsa_message(&data)?, &key)
        }
        _ => unreachable!("validated public-key algorithm"),
    }
}

/// Extract the message bytes for an ML-DSA sign/verify. Like `eddsa`, ML-DSA
/// signs the whole message; the `{digest, H}` form is unwrapped to its inner
/// bytes (OTP ignores the `DigestType` argument for ML-DSA -- probed against
/// OTP 29.0.1). No prehash, no length check.
fn mldsa_message(data: &Term) -> Result<Vec<u8>, Exception> {
    Ok(match get_sign_input(data)? {
        SignInput::Plaintext(m) | SignInput::Prehashed(m) => m,
    })
}

// ---------------------------------------------------------------------------
// BIF: verify/5
// ---------------------------------------------------------------------------

/// `crypto:verify(Algorithm, DigestType, Data, Signature, Key) -> boolean()`
///
/// - `rsa` + sha types: PKCS1v1.5 verification. Key = `[E, N]` (public).
/// - `ecdsa` + `sha256`: secp256r1.
/// - `ecdsa` + `sha384`: secp384r1.
/// - `ecdsa` + `sha512`: secp521r1.
///
/// Returns `true` or `false`.
///
/// OTP source: `lib/crypto/src/crypto.erl:verify/5`
///
/// # Errors
///
/// The same argument faults as `sign/4`: `error:badarg` for a malformed `Data`,
/// `DigestType`, `Signature`, or `Key` term. Unknown algorithms retain OTP's
/// structured `pkey.c` provider error, while known unavailable algorithms are
/// `error:notsup`. A signature that simply does not verify is `false`,
/// not an error.
#[dreamvm_bif_macro::bif(module = "crypto", name = "verify", arity = 5, cost = 80)]
pub fn bif_verify_5(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    signature: Term,
    key: Term,
) -> Result<Term, Exception> {
    let reported_args = vec![
        algorithm.clone(),
        digest_type.clone(),
        data.clone(),
        signature.clone(),
        key.clone(),
        Term::nil(),
    ];
    let algo = validate_pkey_algorithm(&algorithm, "verify", reported_args.clone())?;
    validate_pkey_digest(&algo, &digest_type, "verify", reported_args)?;
    let verified = match algo.as_str() {
        "rsa" => rsa_verify(&digest_type, &data, &signature, &key)?,
        "ecdsa" => ecdsa_verify(&digest_type, &data, &signature, &key)?,
        "dss" => dss_verify(&digest_type, &data, &signature, &key)?,
        "eddsa" => eddsa_verify(&data, &signature, &key)?,
        "mldsa44" | "mldsa65" | "mldsa87" => {
            crate::mldsa::dispatch_verify(&algo, &mldsa_message(&data)?, &signature, &key)?
        }
        _ => unreachable!("validated public-key algorithm"),
    };
    Ok(bool_atom(verified))
}

// ---------------------------------------------------------------------------
// BIF: sign/5  (RSA padding options: PKCS#1 v1.5 + PSS)
// ---------------------------------------------------------------------------

/// `crypto:sign(Algorithm, DigestType, Data, Key, Options) -> Signature`
///
/// Adds the `Options` proplist over `sign/4`. For `rsa`, `Options` may select
/// PSS padding (`{rsa_padding, rsa_pkcs1_pss_padding}`) with an optional
/// `{rsa_pss_saltlen, N}`. For `ecdsa`/`eddsa`, OTP rejects a non-empty option
/// list (`get_pkey_sign_options`: "Only RSA supports Options"); an empty list
/// behaves exactly like `sign/4`.
///
/// OTP source: `lib/crypto/src/crypto.erl:sign/5`,
///             `lib/crypto/c_src/pkey.c:get_pkey_sign_options`.
///
/// # Errors
///
/// The same faults as `sign/4`, plus `error:badarg` for a malformed option list,
/// for an option `rsa` does not define, and for a non-empty option list on
/// `ecdsa` / `eddsa`, which OTP rejects with "Only RSA supports Options"
/// (`lib/crypto/c_src/pkey.c:get_pkey_sign_options`).
#[dreamvm_bif_macro::bif(module = "crypto", name = "sign", arity = 5, cost = 100)]
pub fn bif_sign_5(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    key: Term,
    options: Term,
) -> Result<Term, Exception> {
    let reported_args = vec![
        algorithm.clone(),
        digest_type.clone(),
        data.clone(),
        key.clone(),
        options.clone(),
    ];
    let algo = validate_pkey_algorithm(&algorithm, "sign", reported_args.clone())?;
    validate_pkey_digest(&algo, &digest_type, "sign", reported_args)?;
    match algo.as_str() {
        "rsa" => rsa_sign_with_options(&digest_type, &data, &key, &options),
        "ecdsa" | "dss" | "eddsa" | "mldsa44" | "mldsa65" | "mldsa87" => {
            // OTP: only RSA supports Options; a non-empty list is badarg
            // ("Only RSA supports Options", pkey.c:417). An empty list makes
            // sign/5 behave like sign/4.
            require_empty_options(&options)?;
            match algo.as_str() {
                "ecdsa" => ecdsa_sign(&digest_type, &data, &key),
                "dss" => dss_sign(&digest_type, &data, &key),
                "eddsa" => eddsa_sign(&data, &key),
                _ => crate::mldsa::dispatch_sign(&algo, &mldsa_message(&data)?, &key),
            }
        }
        _ => unreachable!("validated public-key algorithm"),
    }
}

// ---------------------------------------------------------------------------
// BIF: verify/6  (RSA padding options: PKCS#1 v1.5 + PSS)
// ---------------------------------------------------------------------------

/// `crypto:verify(Algorithm, DigestType, Data, Signature, Key, Options) -> boolean()`
///
/// The options counterpart of `verify/5`, mirroring `sign/5`.
///
/// OTP source: `lib/crypto/src/crypto.erl:verify/6`.
///
/// # Errors
///
/// The same faults as `sign/5`, against `verify/5`'s argument set.
#[dreamvm_bif_macro::bif(module = "crypto", name = "verify", arity = 6, cost = 80)]
pub fn bif_verify_6(
    algorithm: Term,
    digest_type: Term,
    data: Term,
    signature: Term,
    key: Term,
    options: Term,
) -> Result<Term, Exception> {
    let reported_args = vec![
        algorithm.clone(),
        digest_type.clone(),
        data.clone(),
        signature.clone(),
        key.clone(),
        options.clone(),
    ];
    let algo = validate_pkey_algorithm(&algorithm, "verify", reported_args.clone())?;
    validate_pkey_digest(&algo, &digest_type, "verify", reported_args)?;
    let verified = match algo.as_str() {
        "rsa" => rsa_verify_with_options(&digest_type, &data, &signature, &key, &options)?,
        "ecdsa" => {
            require_empty_options(&options)?;
            ecdsa_verify(&digest_type, &data, &signature, &key)?
        }
        "dss" => {
            require_empty_options(&options)?;
            dss_verify(&digest_type, &data, &signature, &key)?
        }
        "eddsa" => {
            require_empty_options(&options)?;
            eddsa_verify(&data, &signature, &key)?
        }
        "mldsa44" | "mldsa65" | "mldsa87" => {
            require_empty_options(&options)?;
            crate::mldsa::dispatch_verify(&algo, &mldsa_message(&data)?, &signature, &key)?
        }
        _ => unreachable!("validated public-key algorithm"),
    };
    Ok(bool_atom(verified))
}

/// OTP rejects a non-empty `Options` list for any non-RSA algorithm
/// (`get_pkey_sign_options`: "Only RSA supports Options"). An empty list is the
/// no-op case that makes `sign/5`/`verify/6` behave like `sign/4`/`verify/5`.
fn require_empty_options(options: &Term) -> Result<(), Exception> {
    match options.view() {
        ReprView::Nil => Ok(()),
        ReprView::Cons(_, _) => Err(Exception::error(Term::atom(atom_badarg().clone()))),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// Intern the `true`/`false` result atom.
fn bool_atom(b: bool) -> Term {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = if b {
        TRUE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("ascii"))
    } else {
        FALSE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("ascii"))
    };
    Term::atom(atom.clone())
}

// ---------------------------------------------------------------------------
// Data helpers
// ---------------------------------------------------------------------------

/// Signing/verification input after unwrapping the OTP `Msg` argument.
///
/// OTP accepts `Msg :: iodata() | {digest, iodata()}`. The plaintext form is
/// hashed by the signature primitive; the `{digest, _}` form is treated as the
/// already-computed digest and fed to the primitive directly (no second hash).
/// OTP source: `lib/crypto/c_src/pkey.c:get_pkey_sign_digest`.
enum SignInput {
    /// Plaintext to be hashed with the named digest before signing.
    Plaintext(Vec<u8>),
    /// Pre-computed digest bytes, signed/verified directly (no re-hash).
    Prehashed(Vec<u8>),
}

/// Extract the signing input: `iodata()` (plaintext) or `{digest, Binary}`
/// (pre-hashed). OTP source: `lib/crypto/c_src/pkey.c:get_pkey_sign_digest`.
fn get_sign_input(data: &Term) -> Result<SignInput, Exception> {
    if let ReprView::Tuple(parts) = data.view()
        && parts.len() == 2
        && let ReprView::Atom(a) = parts[0].view()
        && a.atom().as_str() == "digest"
    {
        return Ok(SignInput::Prehashed(
            flatten_iodata(&parts[1])?.into_owned(),
        ));
    }
    Ok(SignInput::Plaintext(flatten_iodata(data)?.into_owned()))
}

/// Expected digest length in bytes for a named OTP digest type.
///
/// OTP validates `{digest, Bin}` against `EVP_MD_size(md)` and raises `badarg`
/// on a size mismatch (`lib/crypto/c_src/pkey.c:get_pkey_sign_digest`).
///
/// Covers the full fixed-length digest set OTP accepts for sign/verify (probed
/// against OTP 29.0.1 via `byte_size(crypto:hash(D, <<>>))`). `none` and any
/// unrecognised atom return `None`, so the length check is skipped -- matching
/// raw RSA (`crypto:sign(rsa, none, ...)`), where there is no fixed size.
fn digest_len(digest_type: &str) -> Option<usize> {
    match digest_type {
        "md4" | "md5" => Some(16),
        "ripemd160" | "sha" => Some(20),
        "sha224" | "sha512_224" | "sha3_224" => Some(28),
        "sha256" | "sha512_256" | "sha3_256" | "blake2s" | "sm3" => Some(32),
        "sha384" | "sha3_384" => Some(48),
        "sha512" | "sha3_512" | "blake2b" => Some(64),
        _ => None,
    }
}

/// Reject the `sha1` atom as a digest type, matching OTP 29.0.1.
///
/// The canonical (and only) OTP SHA-1 digest atom is `sha`. OTP's
/// `get_pkey_sign_digest` / `get_pkey_digest_type` (`lib/crypto/c_src/pkey.c`)
/// validate the digest atom up front and raise `error:badarg` "Bad digest
/// type" (`pkey.c:278`) for `sha1` -- it is not in the digest table. Probed
/// live against OTP 29.0.1 (`crypto:sign(rsa, sha1, _, _)` => badarg). DREAM
/// formerly accepted `sha1` as an alias here; that was a BEAM-compat
/// divergence (it changed the observable result on an input OTP rejects).
fn reject_sha1_digest(digest_type: &str) -> Result<(), Exception> {
    if digest_type == "sha1" {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    Ok(())
}

/// Validate that a pre-hashed digest matches the named digest's output length,
/// mirroring OTP's `EVP_MD_size` check.
fn check_prehash_len(digest_type: &str, prehash: &[u8]) -> Result<(), Exception> {
    if let Some(expected) = digest_len(digest_type)
        && prehash.len() != expected
    {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// RSA signature padding (sign/5 + verify/6 Options)
// ---------------------------------------------------------------------------

/// The RSA signature padding selected by the `sign/5` / `verify/6` `Options`
/// proplist. Defaults to PKCS#1 v1.5 (matching OTP's default for `rsa`).
#[derive(Clone)]
enum RsaSigPadding {
    Pkcs1,
    /// ANSI X9.31 deterministic signature padding via the optional OpenSSL
    /// backend. The pure-Rust `rsa` crate does not implement this legacy mode.
    X931,
    /// PSS with a resolved salt length in bytes.
    Pss {
        /// Resolved PSS salt length semantics.
        salt_len: PssSaltLen,
        /// The MGF1 digest, when it differs from the signing digest. `None`
        /// means MGF1 uses the signing digest (OTP's default:
        /// `opt->rsa_mgf1_md = md` when `{rsa_mgf1_md, _}` is absent) -- that
        /// case takes the fast `rsa`-crate path. `Some(md)` means a distinct
        /// MGF1 digest was requested (`{rsa_mgf1_md, X}` with `X != digest`),
        /// which the `rsa` crate cannot express, so it takes the hand-rolled
        /// EMSA-PSS path (`emsa_pss_sign` / `emsa_pss_verify`).
        mgf1_md: Option<String>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RsaSigPaddingSelection {
    Pkcs1,
    Pss,
    X931,
}

/// PSS salt length semantics, mirroring OpenSSL's three constants.
///
/// - `Exact(n)` -- verify/sign with exactly `n` bytes of salt. Covers the OTP
///   default (digest length), `{rsa_pss_saltlen, -1}` (RSA_PSS_SALTLEN_DIGEST),
///   `{rsa_pss_saltlen, -2}` on SIGN (resolves to digest length in OTP-29), and
///   any explicit non-negative salt length.
/// - `Auto` -- `{rsa_pss_saltlen, -2}` on VERIFY only: OpenSSL
///   `RSA_PSS_SALTLEN_AUTO`, which accepts any valid salt length embedded in the
///   signature. Probe-confirmed (OTP 29.0.1): salt 0/1/16/32/48/64/100/200/222
///   all verify true under saltlen=-2. Not applicable to signing.
#[derive(Clone, Copy)]
enum PssSaltLen {
    /// Fixed salt length: used for both signing and for strict verification.
    Exact(usize),
    /// Auto-detect salt from the EMSA-PSS structure. Verify only; meaningless
    /// for signing (OTP resolves -2 to digest-length on sign).
    Auto,
}

/// Parse the `sign/5` / `verify/6` `Options` proplist for RSA.
///
/// Supported (KAT-verified against OTP 29.0.1):
/// - `{rsa_padding, rsa_pkcs1_padding}` (default) -> PKCS#1 v1.5.
/// - `{rsa_padding, rsa_pkcs1_pss_padding}` -> PSS, MGF1 = signing digest,
///   salt length = digest length by default.
/// - `{rsa_pss_saltlen, N}` with `N >= 0` -> explicit salt length.
/// - `{rsa_pss_saltlen, -1}` -> digest length (OpenSSL `RSA_PSS_SALTLEN_DIGEST`).
/// - `{rsa_pss_saltlen, -2}` on SIGN -> digest length (OTP-29 probe: -2 signed
///   PSS strict-verifies only under salt=32 for sha256, not under 222).
/// - `{rsa_pss_saltlen, -2}` on VERIFY -> `PssSaltLen::Auto` (OpenSSL
///   `RSA_PSS_SALTLEN_AUTO`): accepts any valid salt embedded in the signature.
///   OTP probe: all salt lengths 0..=222 verify true under saltlen=-2.
///
/// - `{rsa_mgf1_md, X}` where X differs from the signing digest -> the distinct
///   MGF1 digest is carried on `RsaSigPadding::Pss.mgf1_md` and handled by the
///   hand-rolled EMSA-PSS path (`emsa_pss_sign` / `emsa_pss_verify`), since the
///   `rsa` crate ties MGF1 to the signing digest. `X` must be a built
///   fixed-length digest (an unknown atom / `sha1` is `badarg` "Bad digest
///   type", matching OTP). A matching `X` stays on the fast rsa-crate path.
///
/// Not supported (documented divergence -- returns `badarg`):
/// - `{rsa_pss_saltlen, N}` with `N < -2`: `badarg` (matches OTP's range check
///   in `lib/crypto/c_src/pkey.c:462`).
///
/// `for_verify` distinguishes the `-2` handling between sign and verify.
/// OTP source: `lib/crypto/c_src/pkey.c:402-468` (`get_pkey_sign_options`).
fn parse_rsa_sig_options(
    options: &Term,
    digest_type: &str,
    for_verify: bool,
) -> Result<RsaSigPadding, Exception> {
    let digest_bytes = digest_len(digest_type);
    let mut padding = RsaSigPaddingSelection::Pkcs1;
    let mut explicit_saltlen: Option<i64> = None;
    // The MGF1 digest, if a distinct one was requested. `None` = default (MGF1
    // uses the signing digest -> fast rsa-crate path).
    let mut mgf1_md: Option<String> = None;

    let mut cursor = options;
    loop {
        match cursor.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                let ReprView::Tuple(pair) = head.view() else {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                if pair.len() != 2 {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                }
                let ReprView::Atom(k) = pair[0].view() else {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                };
                match k.atom().as_str() {
                    "rsa_padding" | "rsa_pad" => match pair[1].view() {
                        ReprView::Atom(v) => match v.atom().as_str() {
                            "rsa_pkcs1_padding" => padding = RsaSigPaddingSelection::Pkcs1,
                            "rsa_pkcs1_pss_padding" => padding = RsaSigPaddingSelection::Pss,
                            "rsa_x931_padding" => padding = RsaSigPaddingSelection::X931,
                            // no_padding and encryption-only modes are not
                            // valid signature paddings.
                            _ => {
                                return Err(Exception::error(Term::atom(atom_notsup().clone())));
                            }
                        },
                        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                    },
                    "rsa_pss_saltlen" => match pair[1].view() {
                        ReprView::Int(n) => {
                            if n < -2 {
                                return Err(Exception::error(Term::atom(atom_badarg().clone())));
                            }
                            explicit_saltlen = Some(n);
                        }
                        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                    },
                    "rsa_mgf1_md" => {
                        // A distinct MGF1 digest (X != signing digest) is now
                        // supported via the hand-rolled EMSA-PSS path -- the `rsa`
                        // crate ties MGF1 to the signing digest, so we compute
                        // EMSA-PSS directly (num-bigint RSA primitive + an
                        // independent MGF1 hash). A matching md stays on the fast
                        // rsa-crate path (`mgf1_md` remains `None`).
                        match pair[1].view() {
                            ReprView::Atom(v) if v.atom().as_str() == digest_type => {}
                            ReprView::Atom(v) => {
                                let md = v.atom().as_str().to_string();
                                // The MGF1 digest must be a built fixed-length
                                // digest (OTP validates it via `EVP_get_digestbyname`
                                // -> "Bad digest type" `badarg` otherwise). `sha1`
                                // and any unknown atom have no `digest_len`.
                                if digest_len(&md).is_none() {
                                    return Err(Exception::error(Term::atom(
                                        atom_badarg().clone(),
                                    )));
                                }
                                mgf1_md = Some(md);
                            }
                            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                        }
                    }
                    _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
                }
                cursor = tail;
            }
            _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
        }
    }

    if padding == RsaSigPaddingSelection::X931 {
        return Ok(RsaSigPadding::X931);
    }
    if padding == RsaSigPaddingSelection::Pkcs1 {
        // A salt length option is only meaningful for PSS; OTP ignores it for
        // PKCS#1 v1.5, so we do too.
        return Ok(RsaSigPadding::Pkcs1);
    }

    // Resolve the PSS salt length. digest_len is required for PSS (the signing
    // digest must be a known size).
    let digest_bytes = digest_bytes.ok_or_else(|| {
        // An unknown digest for PSS cannot resolve a default salt length.
        Exception::error(Term::atom(atom_notsup().clone()))
    })?;
    let salt_len = match explicit_saltlen {
        None => PssSaltLen::Exact(digest_bytes), // OTP default for PSS: digest length.
        Some(-1) => PssSaltLen::Exact(digest_bytes), // RSA_PSS_SALTLEN_DIGEST.
        Some(-2) if for_verify => PssSaltLen::Auto, // RSA_PSS_SALTLEN_AUTO on verify.
        Some(-2) => PssSaltLen::Exact(digest_bytes), // MAX on SIGN -> digest length (OTP probe).
        Some(n) => PssSaltLen::Exact(n as usize), // n >= 0: explicit.
    };
    Ok(RsaSigPadding::Pss { salt_len, mgf1_md })
}

// ---------------------------------------------------------------------------
// RSA sign / verify
// ---------------------------------------------------------------------------

fn rsa_sign(digest_type: &Term, data: &Term, key: &Term) -> Result<Term, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    reject_sha1_digest(&dt)?;
    let input = get_sign_input(data)?;
    let priv_key = parse_rsa_private_key(key)?;

    use rand::rngs::OsRng;
    use rsa::signature::RandomizedSigner;
    use rsa::signature::SignatureEncoding;
    use rsa::signature::hazmat::PrehashSigner;

    // Plaintext: hash with the named digest, then sign (`sign_with_rng`).
    // `{digest, Bin}`: sign the digest bytes directly (`sign_prehash`), after
    // validating the size, to match OTP's `get_pkey_sign_digest`.
    macro_rules! do_sign {
        ($D:ty) => {{
            use rsa::pkcs1v15::SigningKey;
            let sk = SigningKey::<$D>::new(priv_key);
            match &input {
                SignInput::Plaintext(msg) => sk.sign_with_rng(&mut OsRng, msg).to_bytes().to_vec(),
                SignInput::Prehashed(prehash) => {
                    check_prehash_len(&dt, prehash)?;
                    sk.sign_prehash(prehash)
                        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
                        .to_bytes()
                        .to_vec()
                }
            }
        }};
    }

    let sig = match dt.as_str() {
        "sha" => do_sign!(sha1::Sha1),
        "sha256" => do_sign!(sha2::Sha256),
        "sha384" => do_sign!(sha2::Sha384),
        "sha512" => do_sign!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    Ok(Term::binary(sig))
}

fn rsa_verify(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    reject_sha1_digest(&dt)?;
    let input = get_sign_input(data)?;
    let sig_bytes = flatten_iodata(signature)?;
    let pub_key = parse_rsa_public_key(key)?;

    use rsa::signature::Verifier;
    use rsa::signature::hazmat::PrehashVerifier;

    macro_rules! do_verify {
        ($D:ty) => {{
            use rsa::pkcs1v15::{Signature, VerifyingKey};
            let vk = VerifyingKey::<$D>::new(pub_key);
            let sig = Signature::try_from(sig_bytes.as_ref())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            match &input {
                SignInput::Plaintext(msg) => vk.verify(msg, &sig).is_ok(),
                SignInput::Prehashed(prehash) => {
                    check_prehash_len(&dt, prehash)?;
                    vk.verify_prehash(prehash, &sig).is_ok()
                }
            }
        }};
    }

    let ok = match dt.as_str() {
        "sha" => do_verify!(sha1::Sha1),
        "sha256" => do_verify!(sha2::Sha256),
        "sha384" => do_verify!(sha2::Sha384),
        "sha512" => do_verify!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    Ok(ok)
}

// ---------------------------------------------------------------------------
// RSA-PSS sign / verify (sign/5 + verify/6)
// ---------------------------------------------------------------------------

fn rsa_pss_sign(
    digest_type: &str,
    salt_len: usize,
    input: &SignInput,
    priv_key: rsa::RsaPrivateKey,
) -> Result<Vec<u8>, Exception> {
    use rand::rngs::OsRng;
    use rsa::pss::SigningKey;
    use rsa::signature::hazmat::RandomizedPrehashSigner;
    use rsa::signature::{RandomizedSigner, SignatureEncoding};

    macro_rules! do_sign {
        ($D:ty) => {{
            let sk = SigningKey::<$D>::new_with_salt_len(priv_key, salt_len);
            match input {
                SignInput::Plaintext(msg) => sk.sign_with_rng(&mut OsRng, msg).to_bytes().to_vec(),
                SignInput::Prehashed(prehash) => {
                    check_prehash_len(digest_type, prehash)?;
                    sk.sign_prehash_with_rng(&mut OsRng, prehash)
                        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
                        .to_bytes()
                        .to_vec()
                }
            }
        }};
    }

    let sig = match digest_type {
        "sha" => do_sign!(sha1::Sha1),
        "sha256" => do_sign!(sha2::Sha256),
        "sha384" => do_sign!(sha2::Sha384),
        "sha512" => do_sign!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };
    Ok(sig)
}

fn rsa_pss_verify(
    digest_type: &str,
    salt_len: usize,
    input: &SignInput,
    sig_bytes: &[u8],
    pub_key: rsa::RsaPublicKey,
) -> Result<bool, Exception> {
    use rsa::pss::{Signature, VerifyingKey};
    use rsa::signature::Verifier;
    use rsa::signature::hazmat::PrehashVerifier;

    let sig = Signature::try_from(sig_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    macro_rules! do_verify {
        ($D:ty) => {{
            let vk = VerifyingKey::<$D>::new_with_salt_len(pub_key, salt_len);
            match input {
                SignInput::Plaintext(msg) => vk.verify(msg, &sig).is_ok(),
                SignInput::Prehashed(prehash) => {
                    check_prehash_len(digest_type, prehash)?;
                    vk.verify_prehash(prehash, &sig).is_ok()
                }
            }
        }};
    }

    let ok = match digest_type {
        "sha" => do_verify!(sha1::Sha1),
        "sha256" => do_verify!(sha2::Sha256),
        "sha384" => do_verify!(sha2::Sha384),
        "sha512" => do_verify!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };
    Ok(ok)
}

/// PSS verify with auto-salt-length detection. Implements OTP's
/// `{rsa_pss_saltlen, -2}` on VERIFY = OpenSSL `RSA_PSS_SALTLEN_AUTO`.
///
/// OTP probe (OTP 29.0.1, RSA-2048, sha256): saltlen=-2 on verify accepts
/// any salt length that is structurally valid (0..=222 all verified true).
///
/// Implementation: we reconstruct the EMSA-PSS encoded message (EM) by doing
/// the RSA public-key modular exponentiation directly (m = sig^e mod n), then
/// unmask the DB using MGF1 to locate the 0x01 separator byte, thereby
/// determining the actual salt length embedded in the signature. We then call
/// `rsa_pss_verify` with the detected length.
///
/// This does not require the `rsa::hazmat` feature; the RSA primitive is
/// just `BigUint::modpow(e, n)`, the same operation used in `mod_pow/3`.
///
/// RFC 8017 sec 9.1.2 EMSA-PSS-VERIFY defines the structure:
///   EM = maskedDB || H || 0xBC
///   DB (after MGF1 unmask) = 0x00...0x00 || 0x01 || salt
/// The salt length is `em_len - h_len - 1 - (len of leading zeros)`.
fn rsa_pss_verify_auto_salt(
    digest_type: &str,
    input: &SignInput,
    sig_bytes: &[u8],
    pub_key: rsa::RsaPublicKey,
) -> Result<bool, Exception> {
    use rsa::traits::PublicKeyParts;

    let key_len = pub_key.size(); // bytes = ceil(modulus_bits / 8)
    if sig_bytes.len() != key_len {
        return Ok(false);
    }

    let h_len = match digest_len(digest_type) {
        Some(n) => n,
        None => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    // em_bits = modulus_bits - 1 (RFC 8017 sec 8.1.2 step 2).
    let em_bits = pub_key.n().bits() - 1;
    let em_len = em_bits.div_ceil(8);

    // RSA public-key operation: m = sig^e mod n.
    let sig_int = rsa::BigUint::from_bytes_be(sig_bytes);
    if &sig_int >= pub_key.n() {
        return Ok(false);
    }
    let m_int = sig_int.modpow(pub_key.e(), pub_key.n());

    // Pad m to key_len bytes (big-endian, left-padded with zeros).
    let m_bytes = m_int.to_bytes_be();
    if m_bytes.len() > key_len {
        return Ok(false);
    }
    let mut em_full = vec![0u8; key_len];
    em_full[key_len - m_bytes.len()..].copy_from_slice(&m_bytes);
    // The em we work with is the rightmost em_len bytes of em_full.
    let em = &mut em_full[key_len - em_len..];

    // Check 0xBC trailer (RFC 8017 sec 9.1.2 step 4).
    if em[em_len - 1] != 0xBC {
        return Ok(false);
    }

    // Structural check: leftmost 8*em_len - em_bits bits of em[0] must be 0.
    let top_bits = 8 * em_len - em_bits;
    if top_bits > 0 && (em[0] & (0xFF_u8.checked_shl(8 - top_bits as u32).unwrap_or(0))) != 0 {
        return Ok(false);
    }

    if em_len < h_len + 2 {
        return Ok(false);
    }

    // Split: maskedDB = em[0..em_len-h_len-1], H = em[em_len-h_len-1..em_len-1].
    let (masked_db, rest) = em.split_at_mut(em_len - h_len - 1);
    let h = &rest[..h_len];

    // Compute DB = maskedDB XOR MGF1(H, em_len-h_len-1) using the signing digest.
    // We use the DynDigest path via a macro to dispatch on the digest type.
    macro_rules! unmask_db {
        ($D:ty) => {{
            use digest::Digest;
            // MGF1 XOR (inline, matching the `rsa` crate's mgf.rs).
            let mut counter = [0u8; 4];
            let mut i = 0usize;
            // h_seed owned copy: borrow-checker split -- split_at_mut gave us
            // &mut masked_db and &rest; h borrows from rest, but holding &mut
            // masked_db while reading h in the loop is rejected by the borrow
            // checker even though they're non-overlapping. Clone once upfront.
            let h_seed = h.to_vec();
            while i < masked_db.len() {
                let mut buf = h_seed.clone();
                buf.extend_from_slice(&counter);
                let digest_out = <$D>::digest(&buf);
                for &b in digest_out.iter() {
                    if i >= masked_db.len() {
                        break;
                    }
                    masked_db[i] ^= b;
                    i += 1;
                }
                // Increment big-endian 4-byte counter.
                let mut carry = true;
                for b in counter.iter_mut().rev() {
                    if carry {
                        let (v, c) = b.overflowing_add(1);
                        *b = v;
                        carry = c;
                    }
                }
            }
        }};
    }

    match digest_type {
        "sha" => unmask_db!(sha1::Sha1),
        "sha256" => unmask_db!(sha2::Sha256),
        "sha384" => unmask_db!(sha2::Sha384),
        "sha512" => unmask_db!(sha2::Sha512),
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
    let db = masked_db; // now unmasked

    // Clear top bits (RFC 8017 sec 9.1.2 step 9).
    if top_bits > 0 {
        db[0] &= 0xFF_u8.checked_shr(top_bits as u32).unwrap_or(0);
    }

    // Find the 0x01 separator: DB = [0...0] || 0x01 || salt.
    // Scan from the left to find the first non-zero byte; it must be 0x01.
    let sep_pos = match db.iter().position(|&b| b != 0x00) {
        Some(p) => p,
        None => return Ok(false), // no 0x01 found
    };
    if db[sep_pos] != 0x01 {
        return Ok(false);
    }

    // Salt length is the number of bytes after the 0x01 separator.
    let s_len = db.len() - sep_pos - 1;

    // Delegate to the exact-length verifier with the detected salt length.
    // This re-applies the RSA public-key operation internally (double modpow):
    // the rsa crate's VerifyingKey does not expose an EM-injection API, so we
    // cannot reuse the `m_int` computed above. For auto-salt verify, 2x modpow
    // is the unavoidable cost.
    rsa_pss_verify(digest_type, s_len, input, sig_bytes, pub_key)
}

// ---------------------------------------------------------------------------
// Hand-rolled EMSA-PSS with an independent MGF1 digest
//
// OTP/OpenSSL let the MGF1 hash differ from the signing hash
// (`{rsa_mgf1_md, X}`). The `rsa` crate ties MGF1 to the signing digest and
// cannot express this, so for the distinct-MGF1 case we compute EMSA-PSS
// directly per RFC 8017 sec 9.1, with the RSA primitive as a `BigUint::modpow`
// (the same operation `mod_pow/3` and `rsa_pss_verify_auto_salt` already use).
//
// The signing hash (`sign_md`) is used for `mHash` and the `H = Hash(M')`
// step; the MGF1 hash (`mgf_md`) is used only inside `mgf1`. Both accept any
// built fixed-length digest via `digest_fixed` -- matching OTP, which pairs any
// digest with any MGF1 digest.
// ---------------------------------------------------------------------------

/// MGF1 (RFC 8017 App. B.2.1) over an arbitrary built digest. Returns `None`
/// only if `mgf_md` is not a built digest (guarded upstream, so it does not
/// occur in practice).
fn mgf1(mgf_md: &str, seed: &[u8], mask_len: usize) -> Option<Vec<u8>> {
    let mut mask = Vec::with_capacity(mask_len + 64);
    let mut counter: u32 = 0;
    while mask.len() < mask_len {
        let mut buf = Vec::with_capacity(seed.len() + 4);
        buf.extend_from_slice(seed);
        buf.extend_from_slice(&counter.to_be_bytes());
        mask.extend_from_slice(&digest_fixed(mgf_md, &buf)?);
        counter += 1;
    }
    mask.truncate(mask_len);
    Some(mask)
}

/// Resolve the message hash (`mHash`) for an EMSA-PSS operation from the
/// `SignInput`: hash the plaintext with `sign_md`, or take (and length-check)
/// the pre-hashed `{digest, H}` form -- matching the fast-path helpers.
fn emsa_mhash(sign_md: &str, input: &SignInput) -> Result<Vec<u8>, Exception> {
    match input {
        SignInput::Plaintext(msg) => digest_fixed(sign_md, msg)
            .ok_or_else(|| Exception::error(Term::atom(atom_notsup().clone()))),
        SignInput::Prehashed(prehash) => {
            check_prehash_len(sign_md, prehash)?;
            Ok(prehash.clone())
        }
    }
}

/// EMSA-PSS-ENCODE + RSASP1 (RFC 8017 sec 9.1.1 + 8.1.1) with a distinct MGF1
/// digest. Produces the `k`-byte signature. Salt is fresh random of `salt_len`
/// bytes (OTP's default is digest-length salt).
fn emsa_pss_sign(
    sign_md: &str,
    mgf_md: &str,
    salt_len: usize,
    mhash: &[u8],
    priv_key: &rsa::RsaPrivateKey,
) -> Result<Vec<u8>, Exception> {
    use rand::RngCore;
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};

    let badarg = || Exception::error(Term::atom(atom_badarg().clone()));

    let n = priv_key.n();
    let d = priv_key.d();
    let k = priv_key.size();
    let h_len = digest_len(sign_md).ok_or_else(badarg)?;

    // em_bits = modBits - 1 (RFC 8017 sec 8.1.1 step 2 / 9.1.1).
    let em_bits = n.bits() - 1;
    let em_len = em_bits.div_ceil(8);

    // Encoding feasibility (RFC 8017 sec 9.1.1 step 3).
    if em_len < h_len + salt_len + 2 {
        return Err(badarg());
    }

    let mut salt = vec![0u8; salt_len];
    rand::rngs::OsRng.fill_bytes(&mut salt);

    // M' = 0x00_00_00_00_00_00_00_00 || mHash || salt; H = Hash(M').
    let mut m_prime = Vec::with_capacity(8 + mhash.len() + salt_len);
    m_prime.extend_from_slice(&[0u8; 8]);
    m_prime.extend_from_slice(mhash);
    m_prime.extend_from_slice(&salt);
    let h = digest_fixed(sign_md, &m_prime).ok_or_else(badarg)?;

    // DB = PS(0x00*) || 0x01 || salt, length em_len - h_len - 1.
    let ps_len = em_len - salt_len - h_len - 2;
    let mut db = Vec::with_capacity(em_len - h_len - 1);
    db.resize(ps_len, 0u8);
    db.push(0x01);
    db.extend_from_slice(&salt);

    // maskedDB = DB XOR MGF1(H, em_len - h_len - 1) using the MGF1 digest.
    let db_mask = mgf1(mgf_md, &h, em_len - h_len - 1).ok_or_else(badarg)?;
    for (b, m) in db.iter_mut().zip(db_mask.iter()) {
        *b ^= m;
    }

    // Clear the leftmost 8*em_len - em_bits bits (RFC 8017 sec 9.1.1 step 11).
    let top_bits = (8 * em_len - em_bits) as u32;
    if top_bits > 0 {
        db[0] &= 0xFFu8 >> top_bits;
    }

    // EM = maskedDB || H || 0xBC.
    let mut em = db;
    em.extend_from_slice(&h);
    em.push(0xBC);

    // RSASP1: s = EM^d mod n, then I2OSP to k bytes.
    let m_int = rsa::BigUint::from_bytes_be(&em);
    if &m_int >= n {
        return Err(badarg());
    }
    let s_int = m_int.modpow(d, n);
    let s_bytes = s_int.to_bytes_be();
    if s_bytes.len() > k {
        return Err(badarg());
    }
    let mut sig = vec![0u8; k];
    sig[k - s_bytes.len()..].copy_from_slice(&s_bytes);
    Ok(sig)
}

/// RSAVP1 + EMSA-PSS-VERIFY (RFC 8017 sec 8.1.2 + 9.1.2) with a distinct MGF1
/// digest. `salt_len = None` auto-detects the salt from the EM structure
/// (OpenSSL `RSA_PSS_SALTLEN_AUTO`); `Some(n)` verifies against exactly `n`
/// salt bytes. Fails closed to `false` (never a spurious `true`).
fn emsa_pss_verify(
    sign_md: &str,
    mgf_md: &str,
    salt_len: Option<usize>,
    mhash: &[u8],
    sig_bytes: &[u8],
    pub_key: &rsa::RsaPublicKey,
) -> Result<bool, Exception> {
    use rsa::traits::PublicKeyParts;

    let n = pub_key.n();
    let e = pub_key.e();
    let k = pub_key.size();
    let h_len = match digest_len(sign_md) {
        Some(v) => v,
        None => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    if sig_bytes.len() != k {
        return Ok(false);
    }

    // RSAVP1: m = sig^e mod n.
    let s_int = rsa::BigUint::from_bytes_be(sig_bytes);
    if &s_int >= n {
        return Ok(false);
    }
    let m_int = s_int.modpow(e, n);

    let em_bits = n.bits() - 1;
    let em_len = em_bits.div_ceil(8);
    let m_bytes = m_int.to_bytes_be();
    if m_bytes.len() > em_len {
        return Ok(false);
    }
    let mut em = vec![0u8; em_len];
    em[em_len - m_bytes.len()..].copy_from_slice(&m_bytes);

    // 0xBC trailer + minimum length.
    if em_len < h_len + 2 || em[em_len - 1] != 0xBC {
        return Ok(false);
    }

    let top_bits = (8 * em_len - em_bits) as u32;
    if top_bits > 0 && (em[0] & (0xFFu8 << (8 - top_bits))) != 0 {
        return Ok(false);
    }

    // Split maskedDB || H.
    let (masked_db, rest) = em.split_at(em_len - h_len - 1);
    let h = rest[..h_len].to_vec();

    // DB = maskedDB XOR MGF1(H, em_len - h_len - 1) using the MGF1 digest.
    let db_mask = match mgf1(mgf_md, &h, em_len - h_len - 1) {
        Some(v) => v,
        None => return Ok(false),
    };
    let mut db: Vec<u8> = masked_db
        .iter()
        .zip(db_mask.iter())
        .map(|(a, b)| a ^ b)
        .collect();
    if top_bits > 0 {
        db[0] &= 0xFFu8 >> top_bits;
    }

    // Locate the 0x01 separator: DB = 0x00* || 0x01 || salt.
    let sep = match db.iter().position(|&b| b != 0x00) {
        Some(p) if db[p] == 0x01 => p,
        _ => return Ok(false),
    };
    let recovered_salt = &db[sep + 1..];

    // Enforce the requested salt length when one was given (strict verify).
    if let Some(want) = salt_len
        && recovered_salt.len() != want
    {
        return Ok(false);
    }

    // H' = Hash(0x00*8 || mHash || salt); accept iff H' == H.
    let mut m_prime = Vec::with_capacity(8 + mhash.len() + recovered_salt.len());
    m_prime.extend_from_slice(&[0u8; 8]);
    m_prime.extend_from_slice(mhash);
    m_prime.extend_from_slice(recovered_salt);
    let h_prime = match digest_fixed(sign_md, &m_prime) {
        Some(v) => v,
        None => return Ok(false),
    };
    Ok(h_prime == h)
}

/// `crypto:sign(Algorithm, DigestType, Data, Key, Options)` -- RSA with an
/// explicit padding option (PKCS#1 v1.5 or PSS). ECDSA/EdDSA accept no options
/// (OTP: `get_pkey_sign_options` rejects a non-empty list for non-RSA).
fn rsa_sign_with_options(
    digest_type: &Term,
    data: &Term,
    key: &Term,
    options: &Term,
) -> Result<Term, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    reject_sha1_digest(&dt)?;
    match parse_rsa_sig_options(options, &dt, false)? {
        RsaSigPadding::Pkcs1 => rsa_sign(digest_type, data, key),
        RsaSigPadding::X931 => {
            use rsa::pkcs1::EncodeRsaPrivateKey;

            let input = get_sign_input(data)?;
            let prehash = emsa_mhash(&dt, &input)?;
            let private_key = parse_rsa_private_key(key)?;
            let der = private_key
                .to_pkcs1_der()
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            Ok(Term::binary(crate::backend::rsa_x931_sign(
                &dt,
                &prehash,
                der.as_bytes(),
            )?))
        }
        RsaSigPadding::Pss { salt_len, mgf1_md } => {
            let input = get_sign_input(data)?;
            let priv_key = parse_rsa_private_key(key)?;
            // `PssSaltLen::Auto` cannot occur for sign (for_verify=false).
            let salt = match salt_len {
                PssSaltLen::Exact(n) => n,
                PssSaltLen::Auto => unreachable!("Auto salt only valid for verify"),
            };
            let sig = match mgf1_md {
                // Distinct MGF1 digest: hand-rolled EMSA-PSS.
                Some(mgf_md) => {
                    let mhash = emsa_mhash(&dt, &input)?;
                    emsa_pss_sign(&dt, &mgf_md, salt, &mhash, &priv_key)?
                }
                // MGF1 == signing digest: fast rsa-crate path.
                None => rsa_pss_sign(&dt, salt, &input, priv_key)?,
            };
            Ok(Term::binary(sig))
        }
    }
}

fn rsa_verify_with_options(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
    options: &Term,
) -> Result<bool, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    reject_sha1_digest(&dt)?;
    match parse_rsa_sig_options(options, &dt, true)? {
        RsaSigPadding::Pkcs1 => rsa_verify(digest_type, data, signature, key),
        RsaSigPadding::X931 => {
            use rsa::pkcs1::EncodeRsaPublicKey;

            let input = get_sign_input(data)?;
            let prehash = emsa_mhash(&dt, &input)?;
            let signature = flatten_iodata(signature)?;
            let public_key = parse_rsa_public_key(key)?;
            let der = public_key
                .to_pkcs1_der()
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            crate::backend::rsa_x931_verify(&dt, &prehash, signature.as_ref(), der.as_bytes())
        }
        RsaSigPadding::Pss { salt_len, mgf1_md } => {
            let input = get_sign_input(data)?;
            let sig_bytes = flatten_iodata(signature)?;
            let pub_key = parse_rsa_public_key(key)?;
            match mgf1_md {
                // Distinct MGF1 digest: hand-rolled EMSA-PSS verify.
                Some(mgf_md) => {
                    let mhash = emsa_mhash(&dt, &input)?;
                    let salt = match salt_len {
                        PssSaltLen::Exact(n) => Some(n),
                        PssSaltLen::Auto => None, // auto-detect (RSA_PSS_SALTLEN_AUTO)
                    };
                    emsa_pss_verify(&dt, &mgf_md, salt, &mhash, &sig_bytes, &pub_key)
                }
                // MGF1 == signing digest: fast rsa-crate path.
                None => match salt_len {
                    PssSaltLen::Exact(salt) => {
                        rsa_pss_verify(&dt, salt, &input, &sig_bytes, pub_key)
                    }
                    PssSaltLen::Auto => rsa_pss_verify_auto_salt(&dt, &input, &sig_bytes, pub_key),
                },
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ECDSA sign / verify
// ---------------------------------------------------------------------------

/// Hash plaintext bytes with a named OTP digest type, returning the raw digest.
///
/// ECDSA's message digest is **independent of the curve**: OTP/OpenSSL hash the
/// message with whatever digest the caller (or the certificate's signature
/// algorithm) names, then run the curve operation over the resulting digest
/// (truncating to the field bit-length per SEC1 / RFC 6979).
///
/// The accepted digest set is exactly OTP's `crypto:hash/2` set -- ECDSA places
/// no constraint of its own on the digest (probed against OTP 29.0.1:
/// `crypto:verify(ecdsa, D, ...)` returns `false` for *any* built digest --
/// `md4`, `md5`, `ripemd160`, `sha`..`sha512`, `sha3_*`, `blake2b/s`, `sm3` --
/// and raises `badarg` "Bad digest type" only for `none` / unknown atoms). So
/// this delegates to the shared `digest_fixed` helper rather than carrying a
/// narrower curve-specific subset.
///
/// Returns `None` for a digest type that is not a built fixed-length digest
/// (`none`, the XOF atoms, or any unknown atom); the caller maps `None` to
/// `badarg` "Bad digest type" (`lib/crypto/c_src/pkey.c:278`), matching OTP.
fn ecdsa_digest(digest_type: &str, msg: &[u8]) -> Option<Vec<u8>> {
    digest_fixed(digest_type, msg)
}

/// Resolve the ECDSA `Data` argument to the digest bytes that the curve
/// operation runs over, decoupled from the curve.
///
/// - `Plaintext(msg)`: hash `msg` with the named digest (`ecdsa_digest`).
/// - `{digest, D}`: `D` is already the digest -- validate its length against the
///   named digest (OTP's `get_pkey_sign_digest` `EVP_MD_size` check) and use it
///   directly.
///
/// Both forms validate the digest *type* first: an unrecognised digest atom
/// (`none`, a XOF atom, or any unknown atom) raises `badarg` "Bad digest type"
/// (`lib/crypto/c_src/pkey.c:278`), ahead of the key check and ahead of the
/// `{digest,_}` length check. Probed against OTP 29.0.1: `verify(ecdsa,
/// notadigest, {digest,H}, ...)` and `verify(ecdsa, notadigest, Msg, ...,
/// [Pub, bogus_curve])` both raise "Bad digest type"; a `{digest,_}` length
/// mismatch (`pkey.c:338` "Bad binary size") in turn dominates a bogus curve.
///
/// Returns `badarg` for an unrecognised digest type and for a `{digest,_}`
/// length mismatch -- both matching OTP.
fn ecdsa_prehash(digest_type: &str, input: &SignInput) -> Result<Vec<u8>, Exception> {
    match input {
        SignInput::Plaintext(msg) => ecdsa_digest(digest_type, msg)
            .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone()))),
        SignInput::Prehashed(prehash) => {
            // OTP validates the digest type even for the pre-hashed form. An
            // unrecognised digest has no fixed length, so `check_prehash_len`
            // would silently pass it; reject it up front as "Bad digest type".
            if digest_fixed(digest_type, &[]).is_none() {
                return Err(Exception::error(Term::atom(atom_badarg().clone())));
            }
            check_prehash_len(digest_type, prehash)?;
            Ok(prehash.clone())
        }
    }
}

/// Left-pad a big-endian scalar to exactly `width` bytes, mirroring OTP's
/// acceptance of a `key_integer()` private scalar of any width (OpenSSL's
/// `EC_KEY` left-pads the BN to the field order size). `key_integer_to_biguint`
/// strips leading zeroes, so a scalar with a high zero byte yields a short
/// big-endian encoding; handing that directly to `SigningKey::from_bytes`
/// (whose `GenericArray` conversion asserts an exact length) panics instead of
/// signing. Returns `badarg` if the scalar is *wider* than the field order --
/// `from_bytes` would reject an out-of-range scalar anyway, so the over-width
/// case is a genuine bad key.
///
/// Verified against OTP 29.0.1: `crypto:sign(ecdsa, sha256, {digest, H},
/// [16#1234, secp256r1])` and a 31-byte binary scalar both sign without error.
fn pad_scalar_be(scalar: &[u8], width: usize) -> Result<Vec<u8>, Exception> {
    if scalar.len() > width {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let mut padded = vec![0u8; width - scalar.len()];
    padded.extend_from_slice(scalar);
    Ok(padded)
}

/// Left-pad an ECDSA prehash to the curve's field-octet width when it is shorter,
/// matching the SEC1 / RFC 6979 `bits2int` rule that interprets the digest as a
/// big-endian integer (left-zero-padding preserves the value). This is what
/// OpenSSL (and therefore OTP) does when the digest is narrower than the field.
///
/// Why this is needed for P-521 but not P-256/P-384: RustCrypto's
/// `ecdsa::hazmat::bits2field` rejects a prehash shorter than *half* the field
/// (`FieldBytesSize / 2`). P-521's field is 66 bytes, so half is 33 -- a 32-byte
/// SHA-256 digest falls just under the floor and `verify_prehash`/`sign_prehash`
/// would silently fail. SHA-256/384 are >= half of P-256/P-384's fields, so those
/// arms never hit the floor. Left-padding to the full 66-byte width sidesteps the
/// floor while preserving the integer value, so a SHA-256-over-P-521 signature
/// (which OTP accepts -- the digest is independent of the curve) verifies.
///
/// A prehash that is already >= the field width is returned untouched; RustCrypto
/// truncates the leftmost field-width bytes per SEC1 for the over-width case.
fn pad_prehash_to_field(prehash: &[u8], field_width: usize) -> Vec<u8> {
    if prehash.len() >= field_width {
        return prehash.to_vec();
    }
    let mut padded = vec![0u8; field_width - prehash.len()];
    padded.extend_from_slice(prehash);
    padded
}

/// Map a curve atom DREAM does not have an ECDSA backend for to the OTP-faithful
/// error class.
///
/// OTP, given an unbuildable key, raises `error:badarg` ("Couldn't get ECDSA
/// {public,private} key", `lib/crypto/c_src/pkey.c:511,703`) -- a *bad argument*,
/// because no EC key could be constructed for the named curve from the given
/// point/scalar (probed: `bogus_curve`, `ed25519`, `x25519`, and even a real
/// curve label with mismatched point bytes all raise this badarg).
///
/// DREAM wires `secp256r1`/`prime256v1`, `secp384r1`, `secp521r1` (NIST prime,
/// `p256`/`p384`/`p521`) and `secp256k1` (Koblitz, `k256`); those never reach
/// this helper. For every other curve atom we must pick a class:
/// - A name that is **not** a recognised EC curve (true garbage like
///   `bogus_curve`) -> `badarg`, matching OTP's "Couldn't get key" -- the curve
///   argument itself is bad.
/// - A name that **is** a real EC curve OTP supports but DREAM has no Rust
///   backend for (`secp256k1`, `secp192r1`, the brainpool/binary families,
///   etc.) -> honest `notsup`: DREAM cannot perform the operation. This is a
///   loud backend gap, never a silent wrong answer (per the crypto scope doc).
///
/// The recognised-curve set is OTP 29.0.1's `crypto:supports(curves)`, narrowed
/// to the curves that carry ECDSA keys (the prime and binary EC families); the
/// Edwards/Montgomery curves (`ed25519`/`ed448`/`x25519`/`x448`) are *not* ECDSA
/// curves and so fall through to `badarg`, matching the probe above.
const OTP_ECDSA_CURVES: &[&str] = &[
    // NIST / SEC prime curves
    "secp112r1",
    "secp112r2",
    "secp128r1",
    "secp128r2",
    "secp160k1",
    "secp160r1",
    "secp160r2",
    "secp192k1",
    "secp192r1",
    "secp224k1",
    "secp224r1",
    // NOTE: secp256k1 / secp256r1 / secp384r1 / secp521r1 ARE wired (p256 /
    // p384 / p521 / k256) and handled by the match arms above, so they never
    // reach this fallback; they are intentionally omitted from this list,
    // which enumerates only the OTP ECDSA curves DREAM does NOT back.
    // X9.62 prime curves (prime256v1 is an alias of secp256r1)
    "prime192v1",
    "prime192v2",
    "prime192v3",
    "prime239v1",
    "prime239v2",
    "prime239v3",
    "prime256v1",
    // Brainpool
    "brainpoolP160r1",
    "brainpoolP160t1",
    "brainpoolP192r1",
    "brainpoolP192t1",
    "brainpoolP224r1",
    "brainpoolP224t1",
    "brainpoolP256r1",
    "brainpoolP256t1",
    "brainpoolP320r1",
    "brainpoolP320t1",
    "brainpoolP384r1",
    "brainpoolP384t1",
    "brainpoolP512r1",
    "brainpoolP512t1",
    // Binary (characteristic-2) curves
    "sect113r1",
    "sect113r2",
    "sect131r1",
    "sect131r2",
    "sect163k1",
    "sect163r1",
    "sect163r2",
    "sect193r1",
    "sect193r2",
    "sect233k1",
    "sect233r1",
    "sect239k1",
    "sect283k1",
    "sect283r1",
    "sect409k1",
    "sect409r1",
    "sect571k1",
    "sect571r1",
    "c2pnb163v1",
    "c2pnb163v2",
    "c2pnb163v3",
    "c2pnb176v1",
    "c2tnb191v1",
    "c2tnb191v2",
    "c2tnb191v3",
    "c2pnb208w1",
    "c2tnb239v1",
    "c2tnb239v2",
    "c2tnb239v3",
    "c2pnb272w1",
    "c2pnb304w1",
    "c2tnb359v1",
    "c2pnb368w1",
    "c2tnb431r1",
    // WTLS / IPsec EC curves
    "wtls1",
    "wtls3",
    "wtls4",
    "wtls5",
    "wtls6",
    "wtls7",
    "wtls8",
    "wtls9",
    "wtls10",
    "wtls11",
    "wtls12",
    "ipsec3",
    "ipsec4",
];

pub(crate) fn is_known_otp_ec_curve(curve: &str) -> bool {
    matches!(
        curve,
        "secp256r1" | "secp384r1" | "secp521r1" | "secp256k1" | "prime256v1"
    ) || OTP_ECDSA_CURVES.contains(&curve)
}

fn unwired_ecdsa_curve_error(curve: &str) -> Exception {
    if OTP_ECDSA_CURVES.contains(&curve) {
        // Real ECDSA curve, no DREAM backend: honest notsup.
        Exception::error(Term::atom(atom_notsup().clone()))
    } else {
        // Not an EC curve at all: OTP raises badarg ("Couldn't get key").
        Exception::error(Term::atom(atom_badarg().clone()))
    }
}

/// ECDSA sign. The digest type is independent of the curve (see `ecdsa_digest`):
/// the message is hashed with the named digest, then the curve operation signs
/// the digest via the prehash API. This mirrors OTP, which pairs any supported
/// digest with any curve (e.g. a P-256 key signing under SHA-384, as web-PKI
/// certificates routinely do).
fn ecdsa_sign(digest_type: &Term, data: &Term, key: &Term) -> Result<Term, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let input = get_sign_input(data)?;
    let prehash = ecdsa_prehash(&dt, &input)?;

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let priv_bytes_raw = key_integer_to_biguint(&items[0])?.to_bytes_be();
    let curve = match items[1].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let der = match curve.as_str() {
        "secp256r1" | "prime256v1" => {
            use p256::ecdsa::signature::hazmat::PrehashSigner;
            use p256::ecdsa::{Signature, SigningKey};
            let priv_bytes = pad_scalar_be(&priv_bytes_raw, 32)?;
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk
                .sign_prehash(&prehash)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            sig.to_der().as_bytes().to_vec()
        }
        "secp384r1" => {
            use p384::ecdsa::signature::hazmat::PrehashSigner;
            use p384::ecdsa::{Signature, SigningKey};
            let priv_bytes = pad_scalar_be(&priv_bytes_raw, 48)?;
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk
                .sign_prehash(&prehash)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            sig.to_der().as_bytes().to_vec()
        }
        "secp521r1" => {
            use p521::ecdsa::signature::hazmat::PrehashSigner;
            use p521::ecdsa::{Signature, SigningKey};
            // P-521 field elements are 521 bits -> 66 bytes when octet-encoded.
            let priv_bytes = pad_scalar_be(&priv_bytes_raw, 66)?;
            let prehash = pad_prehash_to_field(&prehash, 66);
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk
                .sign_prehash(&prehash)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            sig.to_der().as_bytes().to_vec()
        }
        "secp256k1" => {
            // secp256k1 (Koblitz) shares the 32-byte field width with P-256.
            // k256 is production-grade RustCrypto (unlike the WIP brainpool crates).
            use k256::ecdsa::signature::hazmat::PrehashSigner;
            use k256::ecdsa::{Signature, SigningKey};
            let priv_bytes = pad_scalar_be(&priv_bytes_raw, 32)?;
            let sk = SigningKey::from_bytes(priv_bytes.as_slice().into())
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sig: Signature = sk
                .sign_prehash(&prehash)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            // k256 signatures are normalized to low-S by default (BIP-0062);
            // OpenSSL/OTP does not enforce low-S. Emit the DER as-is: low-S is a
            // valid ECDSA signature that OTP verifies (verified against OTP 29.0.1).
            sig.to_der().as_bytes().to_vec()
        }
        // Exotic curves with no mature pure-Rust backend (brainpool, binary
        // sect*/c2*) are closed by the optional OpenSSL C backend when the
        // `c-openssl` feature is on (ADR 0026); the default build gets `Ok(None)`
        // here and keeps the honest `notsup`/`badarg` classification.
        other => match crate::backend::ecdsa_sign(other, &prehash, &priv_bytes_raw)? {
            Some(der) => der,
            None => return Err(unwired_ecdsa_curve_error(other)),
        },
    };
    Ok(Term::binary(der))
}

/// ECDSA verify. As with `ecdsa_sign`, the digest type is independent of the
/// curve: the message is hashed with the named digest and the curve operation
/// verifies the resulting digest via the prehash API. This is the path
/// `public_key:pkix_path_validation/3` drives per certificate (Msg = the TBS
/// DER plaintext, DigestType = the certificate's signature digest), so the
/// digest must not be constrained by the curve.
///
/// Error semantics match OTP 29.0.1 (probed): a malformed EC public key (point
/// that is not a valid curve element) raises `badarg` ("Couldn't get ECDSA
/// public key"); a bad / unparseable / wrong signature verifies as `false`
/// (fail closed, never a spurious `true`); a bogus (non-curve) atom raises
/// `badarg` and a real-but-unwired curve raises `notsup` (see
/// `unwired_ecdsa_curve_error`); an unrecognised digest type raises `badarg`
/// ("Bad digest type"); a `{digest,_}` length mismatch raises `badarg`.
fn ecdsa_verify(
    digest_type: &Term,
    data: &Term,
    signature: &Term,
    key: &Term,
) -> Result<bool, Exception> {
    let dt = match digest_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let input = get_sign_input(data)?;
    let prehash = ecdsa_prehash(&dt, &input)?;
    let sig_bytes = flatten_iodata(signature)?;

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let point_bytes = match items[0].view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(&items[0])?.to_bytes_be(),
    };
    let curve = match items[1].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match curve.as_str() {
        "secp256r1" | "prime256v1" => {
            use p256::ecdsa::signature::hazmat::PrehashVerifier;
            use p256::ecdsa::{Signature, VerifyingKey};
            // A malformed public-key point is a bad ARGUMENT (OTP raises badarg:
            // "Couldn't get ECDSA public key"). A bad/unparseable signature is
            // just a non-verifying input -- OTP returns `false`.
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let Ok(sig) = Signature::from_der(&sig_bytes) else {
                return Ok(false);
            };
            Ok(vk.verify_prehash(&prehash, &sig).is_ok())
        }
        "secp384r1" => {
            use p384::ecdsa::signature::hazmat::PrehashVerifier;
            use p384::ecdsa::{Signature, VerifyingKey};
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let Ok(sig) = Signature::from_der(&sig_bytes) else {
                return Ok(false);
            };
            Ok(vk.verify_prehash(&prehash, &sig).is_ok())
        }
        "secp521r1" => {
            use p521::ecdsa::signature::hazmat::PrehashVerifier;
            use p521::ecdsa::{Signature, VerifyingKey};
            let prehash = pad_prehash_to_field(&prehash, 66);
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let Ok(sig) = Signature::from_der(&sig_bytes) else {
                return Ok(false);
            };
            Ok(vk.verify_prehash(&prehash, &sig).is_ok())
        }
        "secp256k1" => {
            use k256::ecdsa::signature::hazmat::PrehashVerifier;
            use k256::ecdsa::{Signature, VerifyingKey};
            let vk = VerifyingKey::from_sec1_bytes(&point_bytes)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            // Accept both low-S and high-S DER signatures: OTP/OpenSSL does not
            // enforce low-S, so an OTP-produced secp256k1 signature may carry a
            // high-S value. `Signature::from_der` accepts either; verification is
            // malleability-agnostic (verified against OTP 29.0.1).
            let Ok(sig) = Signature::from_der(&sig_bytes) else {
                return Ok(false);
            };
            Ok(vk.verify_prehash(&prehash, &sig).is_ok())
        }
        // Optional OpenSSL C backend for the exotic curves (ADR 0026); default
        // build gets `Ok(None)` and keeps the honest notsup/badarg class.
        other => match crate::backend::ecdsa_verify(other, &prehash, &sig_bytes, &point_bytes)? {
            Some(v) => Ok(v),
            None => Err(unwired_ecdsa_curve_error(other)),
        },
    }
}

// ---------------------------------------------------------------------------
// EdDSA (Ed25519) sign / verify
// ---------------------------------------------------------------------------

/// EdDSA sign -- pure Ed25519 only (`crypto:sign(eddsa, none, Msg, [Priv,
/// ed25519])`). Wired so DREAM-produced signatures cross-verify under OTP (and
/// vice versa); the verify side is the security-critical deliverable.
///
/// The private key is the 32-byte Ed25519 seed (OTP's `crypto:generate_key(eddsa,
/// ed25519)` returns a 32-byte private key). `Msg` is the whole message; the
/// `{digest, H}` form is unwrapped to `H` and signed as the message (no prehash),
/// matching the verify side and OTP. Returns the 64-byte signature binary.
///
/// A wrong-length private key raises `error:badarg`; `ed448` raises
/// `error:notsup`. OTP source: `lib/crypto/c_src/pkey.c` (EVP_PKEY_ED25519
/// sign path). Backend: `ed25519-dalek` 2.x.
fn eddsa_sign(data: &Term, key: &Term) -> Result<Term, Exception> {
    let msg = match get_sign_input(data)? {
        SignInput::Plaintext(m) | SignInput::Prehashed(m) => m,
    };

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let priv_bytes = match items[0].view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let curve = match items[1].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match curve.as_str() {
        "ed25519" => {
            use ed25519_dalek::{Signer, SigningKey};
            let seed: [u8; 32] = priv_bytes
                .as_slice()
                .try_into()
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let sk = SigningKey::from_bytes(&seed);
            let sig = sk.sign(&msg);
            Ok(Term::binary(sig.to_bytes().to_vec()))
        }
        // Ed448 has no mature pure-Rust backend; the optional OpenSSL C backend
        // closes it when `c-openssl` is on (ADR 0026). Default build -> notsup.
        "ed448" => crate::backend::ed448_sign(&msg, &priv_bytes).map(Term::binary),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

/// EdDSA verify -- pure Ed25519 only (`crypto:verify(eddsa, none, Msg, Sig,
/// [PubKey, ed25519])`).
///
/// Pure Ed25519 (RFC 8032) signs the *whole message* and hashes it internally
/// with SHA-512; there is no external prehash and the `DigestType` is ignored
/// (probed against OTP 29.0.1: `sha256` gives the same result as `none`). The
/// caller's `DigestType` argument is therefore not consulted here.
///
/// `Msg` accepts the OTP `iodata() | {digest, iodata()}` shape via
/// `get_sign_input`; for Ed25519 **both forms are the same message bytes** --
/// `{digest, H}` is unwrapped to `H` and verified as the whole message (probed:
/// `verify(eddsa, none, {digest,H}, Sig, ...)` == `verify(eddsa, none, H, Sig,
/// ...)`), with no digest-length validation. This is unlike RSA/ECDSA, where
/// `{digest, H}` is a true prehash.
///
/// Key shape: `[PubKey, Curve]` where `PubKey` is the 32-byte public key binary
/// and `Curve` is `ed25519`.
///
/// Error / fail-closed semantics, probed against OTP 29.0.1:
/// - valid -> `true`; tampered / wrong-key -> `false`.
/// - malformed *signature* (wrong length / not a valid Ed25519 sig) -> `false`
///   (a bad signature is a non-verifying input, not a bad argument).
/// - malformed *public key* (not 32 bytes / not a valid curve point) ->
///   `error:badarg` ("Couldn't get EDDSA public key", `pkey.c:712`).
/// - `ed448` (and any non-`ed25519` curve) -> `error:notsup` (no Rust backend
///   is a workspace dependency; loud, never a silent wrong answer).
///
/// OTP source: `lib/crypto/c_src/pkey.c` (EVP_PKEY_ED25519 verify path);
/// RFC 8032 (Ed25519). Backend: `ed25519-dalek` 2.x.
fn eddsa_verify(data: &Term, signature: &Term, key: &Term) -> Result<bool, Exception> {
    // Ed25519 signs the whole message; the `{digest, H}` form is unwrapped to
    // its inner bytes and treated as the message (no prehash, no length check).
    let msg = match get_sign_input(data)? {
        SignInput::Plaintext(m) | SignInput::Prehashed(m) => m,
    };
    let sig_bytes = flatten_iodata(signature)?;

    let items = collect_list(key)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let pub_bytes = match items[0].view() {
        ReprView::Binary(b) => b.to_vec(),
        // A non-binary public key is a bad argument, like OTP's "Couldn't get
        // EDDSA public key".
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let curve = match items[1].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match curve.as_str() {
        "ed25519" => {
            use ed25519_dalek::{Signature, VerifyingKey};

            // A wrong-length or off-curve public key is a bad ARGUMENT (OTP
            // raises badarg: "Couldn't get EDDSA public key"), not a `false`.
            let key_arr: [u8; 32] = pub_bytes
                .as_slice()
                .try_into()
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let vk = VerifyingKey::from_bytes(&key_arr)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

            // A wrong-length or malformed signature is a non-verifying INPUT --
            // OTP returns `false`, never a spurious `true`. `Signature::from_slice`
            // rejects anything that is not 64 bytes; fail closed to `false`.
            let Ok(sig) = Signature::from_slice(&sig_bytes) else {
                return Ok(false);
            };
            Ok(vk.verify_strict(&msg, &sig).is_ok())
        }
        // Ed448: closed by the optional OpenSSL C backend when `c-openssl` is on
        // (ADR 0026); default build raises notsup (loud), matching an
        // Ed448-absent OTP build. A wrong-length public key is a bad ARGUMENT.
        "ed448" => crate::backend::ed448_verify(&msg, &sig_bytes, &pub_bytes),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

#[cfg(test)]
mod key_integer_tests {
    use num_bigint::BigInt;
    use num_traits::ToPrimitive;

    use super::*;

    fn assert_badarg<T>(result: Result<T, Exception>) {
        let error = match result {
            Ok(_) => panic!("invalid key_integer must fail"),
            Err(error) => error,
        };
        assert!(
            matches!(
                error.value.view(),
                ReprView::Atom(value) if value.atom().as_str() == "badarg"
            ),
            "invalid key_integer must preserve OTP's badarg reason, got {:?}",
            error.value
        );
    }

    fn assert_reason<T>(result: Result<T, Exception>, expected: &str) {
        let error = match result {
            Ok(_) => panic!("operation must fail with {expected}"),
            Err(error) => error,
        };
        assert!(
            matches!(
                error.value.view(),
                ReprView::Atom(value) if value.atom().as_str() == expected
            ),
            "expected {expected}, got {:?}",
            error.value
        );
    }

    fn assert_conversions(term: &Term, expected: &BigUint) {
        assert_eq!(
            key_integer_to_biguint(term).expect("valid key_integer"),
            *expected
        );
        assert_eq!(
            key_integer_to_rsa_biguint(term).expect("valid RSA key_integer"),
            rsa::BigUint::from_bytes_be(&expected.to_bytes_be())
        );
    }

    #[test]
    fn borrowed_key_integer_view_preserves_every_term_shape() {
        assert_conversions(&Term::binary(Vec::new()), &BigUint::ZERO);
        assert_conversions(
            &Term::binary(vec![0, 0, 0x12, 0x34]),
            &BigUint::from(0x1234_u32),
        );
        assert_conversions(&Term::int(0), &BigUint::ZERO);
        assert_conversions(&Term::int(i64::MAX), &BigUint::from(i64::MAX as u64));

        let wide = (BigUint::from(1_u8) << 4_095_usize)
            | (BigUint::from(1_u8) << 2_047_usize)
            | BigUint::from(0xfeed_beef_u32);
        assert_conversions(&Term::bigint(BigInt::from(wide.clone())), &wide);
    }

    #[test]
    fn negative_key_integers_use_otps_minimal_twos_complement_octets() {
        let cases = [
            (BigInt::from(-1), vec![0xff]),
            (BigInt::from(-128), vec![0x80]),
            (BigInt::from(-129), vec![0xff, 0x7f]),
            (BigInt::from(-255), vec![0xff, 0x01]),
            (BigInt::from(-256), vec![0xff, 0x00]),
            (BigInt::from(-32_768), vec![0x80, 0x00]),
            (BigInt::from(-32_769), vec![0xff, 0x7f, 0xff]),
            (
                BigInt::from(i64::MIN),
                vec![0x80, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            ),
            (
                BigInt::from(i64::MIN) - 1,
                vec![0xff, 0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            ),
        ];

        for (signed, encoded) in cases {
            let term = signed
                .to_i64()
                .map(Term::int)
                .unwrap_or_else(|| Term::bigint(signed));
            assert_conversions(&term, &BigUint::from_bytes_be(&encoded));
        }
    }

    #[test]
    fn integer_headed_component_lists_validate_every_member_as_integer() {
        let integer_then_binary = [Term::int(257), Term::binary(vec![3])];
        assert_reason(
            wrapped_key_integer_list_to_biguints(&integer_then_binary, 2),
            "badarith",
        );

        let invalid_after_consumed_prefix = [Term::int(1), Term::int(2), Term::float(3.0)];
        assert_reason(
            wrapped_key_integer_list_to_biguints(&invalid_after_consumed_prefix, 2),
            "badarith",
        );

        let binary_then_integer = [Term::binary(vec![1, 1]), Term::int(3)];
        assert_badarg(wrapped_key_integer_list_to_biguints(
            &binary_then_integer,
            2,
        ));
    }

    #[test]
    fn limb_adapters_match_the_former_byte_seam_across_magnitudes() {
        // Deterministic coverage of limb boundaries and sparse/dense values.
        // The byte conversion is the former implementation and serves as the
        // value oracle; production now copies the borrowed magnitude directly.
        for bits in 0..=4_096_usize {
            let mut value = BigUint::from((bits as u64).wrapping_mul(0x9e37_79b9));
            if bits != 0 {
                value |= BigUint::from(1_u8) << (bits - 1);
            }
            if bits > 65 {
                value |= BigUint::from(0xa5a5_5a5a_u32) << (bits / 2);
            }

            let term = Term::bigint(BigInt::from(value.clone()));
            assert_eq!(
                key_integer_to_biguint(&term).expect("non-negative magnitude"),
                BigUint::from_bytes_be(&value.to_bytes_be()),
                "num-bigint adapter at {bits} bits"
            );
            assert_eq!(
                key_integer_to_rsa_biguint(&term).expect("non-negative magnitude"),
                rsa::BigUint::from_bytes_be(&value.to_bytes_be()),
                "RSA adapter at {bits} bits"
            );
            assert_eq!(
                to_rsa_biguint(&value),
                rsa::BigUint::from_bytes_be(&value.to_bytes_be()),
                "owned num-bigint to RSA adapter at {bits} bits"
            );
        }
    }

    #[test]
    fn non_key_integer_terms_remain_badarg() {
        for term in [Term::float(1.0), Term::nil()] {
            assert_badarg(key_integer_to_biguint(&term));
            assert_badarg(key_integer_to_rsa_biguint(&term));
        }
    }
}

#[cfg(test)]
mod scheduler_class_tests {
    use std::sync::Arc;

    use dreamvm_error::NativeOutcome;
    use dreamvm_resources::{async_bif, blocking_pool};
    use erly_symbols::Atom;
    use rsa::traits::{PrivateKeyParts, PublicKeyParts};

    use super::*;
    use crate::BifTable;

    fn atom(name: &str) -> Term {
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
    }

    fn list(items: impl IntoIterator<Item = Term>) -> Term {
        let mut items: Vec<_> = items.into_iter().collect();
        let mut tail = Term::nil();
        while let Some(item) = items.pop() {
            tail = Term::cons(item, tail);
        }
        tail
    }

    fn binary_component(value: &rsa::BigUint) -> Term {
        Term::binary(value.to_bytes_be())
    }

    fn dispatch_return(table: &BifTable, function: &str, args: &[Term]) -> Term {
        let bif = table
            .lookup("crypto", function, args.len() as u32)
            .unwrap_or_else(|| panic!("crypto:{function}/{} registered", args.len()));
        match table.dispatch(bif, args).expect("valid crypto call") {
            NativeOutcome::Return(term) => term,
            other => panic!(
                "OTP keeps crypto:{function}/{} on the ordinary scheduler, got {other:?}",
                args.len()
            ),
        }
    }

    fn test_pid() -> dreamvm_term::Pid {
        let node = Atom::from_utf8(b"nonode@nohost").expect("static atom");
        dreamvm_term::Pid::external(erly_symbols::Pid::new(node, 1, 0, 0))
    }

    #[test]
    fn ordinary_public_key_operations_stay_direct_and_correct() {
        // Set up the key before installing scheduler attribution. Key generation
        // has its own dirty-CPU contract; this test covers only ordinary
        // mod-exp, crypt, sign, and verify calls over an already-owned key.
        let mut private =
            rsa::RsaPrivateKey::new(&mut rand::rngs::OsRng, 512).expect("test RSA key");
        private.precompute().expect("test RSA CRT values");

        let public_key = list([binary_component(private.e()), binary_component(private.n())]);
        // Five components avoid the Rust backend's deterministic p/q recovery.
        // OTP accepts the same CRT-bearing shape on its ordinary pkey NIF path.
        let private_key = list([
            binary_component(private.e()),
            binary_component(private.n()),
            binary_component(private.d()),
            binary_component(&private.primes()[0]),
            binary_component(&private.primes()[1]),
        ]);

        let accounting = Arc::new(blocking_pool::BlockingPoolAccounting::with_known_pool_size(
            1,
        ));
        blocking_pool::set_current(Arc::clone(&accounting));
        async_bif::set_current_pid(test_pid());

        let table = BifTable::new();
        let mod_result = dispatch_return(
            &table,
            "mod_pow",
            &[Term::int(2), Term::int(10), Term::int(1_000)],
        );
        assert!(
            matches!(mod_result.view(), ReprView::Binary(bytes) if bytes == [24]),
            "2^10 mod 1000 is 24"
        );

        let options = list([Term::tuple(vec![
            atom("rsa_padding"),
            atom("rsa_pkcs1_padding"),
        ])]);
        let message = Term::binary(b"direct".to_vec());
        let ciphertext = dispatch_return(
            &table,
            "public_encrypt",
            &[
                atom("rsa"),
                message.clone(),
                public_key.clone(),
                options.clone(),
            ],
        );
        let plaintext = dispatch_return(
            &table,
            "private_decrypt",
            &[atom("rsa"), ciphertext, private_key.clone(), options],
        );
        assert_eq!(plaintext, message, "RSA encrypt/decrypt round trip");

        let signature = dispatch_return(
            &table,
            "sign",
            &[atom("rsa"), atom("sha256"), message.clone(), private_key],
        );
        let verified = dispatch_return(
            &table,
            "verify",
            &[atom("rsa"), atom("sha256"), message, signature, public_key],
        );
        assert!(
            matches!(verified.view(), ReprView::Atom(value) if value.atom().as_str() == "true"),
            "RSA signature verifies"
        );

        async_bif::clear_current_pid();
        blocking_pool::clear_current();
        assert_eq!(
            accounting.in_flight(),
            0,
            "ordinary public-key operations must not enter the blocking pool"
        );
    }

    #[test]
    fn rsa_public_backend_keeps_the_common_path_bounded() {
        assert_eq!(
            rsa::RsaPublicKey::MAX_SIZE,
            4_096,
            "review scheduling if the backend's public modulus cap changes"
        );
        assert_eq!(
            rsa::RsaPublicKey::MAX_PUB_EXPONENT,
            (1 << 33) - 1,
            "review scheduling if the backend's exponent cap changes"
        );
    }
}
