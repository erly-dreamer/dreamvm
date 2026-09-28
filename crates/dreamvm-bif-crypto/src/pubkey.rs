//! Public-key cryptography BIFs:
//! - `crypto:public_encrypt/4`: RSA PKCS1v1.5 / OAEP encryption with public key.
//! - `crypto:private_decrypt/4`: RSA PKCS1v1.5 / OAEP decryption with private key.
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

use crate::cipher::{crypto_atom, crypto_nif_error, proper_list, with_crypto_error_context};
use crate::hash::{atom_badarg, atom_notsup, flatten_iodata};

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
///   label. All cross-verified against OTP 29.0.5.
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
        // OTP 29.0.5, `private_encrypt(rsa, Block256, Key, [{rsa_padding,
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
/// OTP 29.0.5 (OpenSSL 3, `HAVE_RSA_OAEP_MD` / `HAVE_RSA_MGF1_MD` defined)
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
/// (cross-verified against OTP 29.0.5):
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
/// Intern the `true`/`false` result atom for the retained RSA crypt path.
fn bool_atom(value: bool) -> Term {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = if value {
        TRUE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("ascii"))
    } else {
        FALSE_ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("ascii"))
    };
    Term::atom(atom.clone())
}
