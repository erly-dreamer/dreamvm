//! `crypto:generate_key/{2,3}` -- public/private key pair generation.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:generate_key(Type, Params) -> {Public, Private}
//! crypto:generate_key(Type, Params, PrivateKey) -> {Public, NewPrivate}
//! ```
//!
//! The 2-arity form is equivalent to the 3-arity form with
//! `PrivateKey = undefined` (a freshly-generated private key is created each
//! time).  The 3-arity form re-derives the public key from an existing private
//! key scalar; only the EC and DH types support this.
//!
//! ## Types and output formats
//!
//! | Type   | Params              | Public                     | Private              |
//! |--------|---------------------|----------------------------|----------------------|
//! | `ecdh` | `secp256r1`         | 65-byte uncompressed SEC1  | 32-byte scalar BE    |
//! | `ecdh` | `secp384r1`         | 97-byte uncompressed SEC1  | 48-byte scalar BE    |
//! | `ecdh` | `secp521r1`         | 133-byte uncompressed SEC1 | 66-byte scalar BE    |
//! | `rsa`  | `{ModBits, PubExp}` | `[E, N]` key_integer list  | `[E,N,D,P1,P2,E1,E2,C]` |
//! | `dh`   | `[P, G]`            | `key_integer()` binary     | `key_integer()` binary |
//!
//! `crypto:compute_key/4` mirrors this: `ecdh` over secp256r1/secp384r1/
//! secp521r1/x25519 (raw X-coordinate / 32-byte secret) and `dh` over `[P, G]`
//! (`OthersPublic^MyPrivate mod P`).
//!
//! ## ECDH
//!
//! OTP `ec_generate_key_nif` returns `{PubBin, PrivBin}` where:
//! - `PubBin`  = uncompressed SEC1 encoding (`04 || X || Y`)
//! - `PrivBin` = big-endian private scalar, zero-padded to the field order size
//!
//! OTP source: `lib/crypto/c_src/ec.c:ec_generate_key_nif`.
//! Backend: `p256::SecretKey` / `p384::SecretKey` from the RustCrypto suite.
//!
//! The 3-arity PrivKey-in form reconstructs the public point from the given
//! scalar and returns the same `{Pub, Priv}` tuple.
//!
//! ## RSA
//!
//! OTP generates fresh keys only (no re-derive from PrivKey for RSA).
//! `rsa_generate_key_nif` returns the 8-element private-key list:
//! `[E, N, D, P1, P2, E1, E2, C]` (all big-endian binaries). The Erlang
//! wrapper then splits to `{[E,N], [E,N,D,P1,P2,E1,E2,C]}`.
//!
//! DREAM follows the same split: Public = `[E, N]`, Private = the full 8-elem
//! list when CRT precomputation succeeds, 3-elem list otherwise.
//!
//! OTP source: `lib/crypto/src/crypto.erl:generate_key/3` (rsa arm),
//!             `lib/crypto/c_src/rsa.c:put_rsa_private_key`.
//! Backend: `rsa::RsaPrivateKey::new_with_exp(rng, bits, exp)`.
//!
//! ## DH
//!
//! Classic Diffie-Hellman. Params = `[P, G]` as `key_integer()` binaries.
//! A random private exponent `x` in `[2, P-2]` is chosen when `PrivateKey`
//! is `undefined`; the public value `y = G^x mod P` is computed with
//! `num-bigint::BigUint::modpow`.
//!
//! Returns `{y_bin, x_bin}` where both are big-endian binaries.
//!
//! **Documented divergence -- DH `generate_key/3` with an explicit private key.**
//! OTP 29 links OpenSSL 3.0, and OpenSSL 3.0's `EVP_PKEY_keygen` *ignores* a
//! caller-supplied DH private key: `crypto:generate_key(dh, [P,G], PrivKey)`
//! generates a fresh random scalar every call (verified live -- two calls return
//! distinct keypairs and the returned private key is not the supplied value).
//! DREAM instead *honours* the supplied private key and re-derives
//! deterministically (`y = G^PrivKey mod P`). The divergence only affects the
//! random-vs-honoured choice on an explicit-private-key `generate_key/3` call; it
//! never reaches the wire, since the agreement primitive
//! (`compute_key/4`, below) is the byte-faithful, deterministic part both VMs
//! share. DREAM's deterministic re-derive is the more useful contract for a VM
//! (a supplied private key is supplied for a reason), so it is kept rather than
//! copying OpenSSL 3.0's surprising no-op semantics. The 2-arity / `undefined`
//! path (fresh random key) matches OTP behaviourally.
//!
//! ## DH compute_key
//!
//! `crypto:compute_key(dh, OthersPublic, MyPrivate, [P, G])` ->
//! `OthersPublic^MyPrivate mod P` as a big-endian binary. This *is* deterministic
//! in OTP and honours `MyPrivate` (it matches `crypto:mod_pow/3` exactly,
//! verified live), so DREAM pins it byte-for-byte against OTP 29.0.1. This is the
//! primitive the SSH (`ssh_transport`) and TLS-1.2 finite-field key exchanges
//! drive.
//!
//! OTP source: `lib/crypto/c_src/dh.c:dh_generate_key_nif`,
//!             `dh_compute_key_nif`,
//!             `lib/crypto/src/crypto.erl:generate_key/3` (dh arm).
//! Backend: `num-bigint::BigUint::modpow` + `rand::rngs::OsRng`.
//!
//! ## EdDSA (Ed25519)
//!
//! OTP `evp_generate_key_nif` for `eddsa` returns `{PubBin, PrivBin}` where:
//! - `PubBin`  = 32-byte raw Ed25519 public key
//! - `PrivBin` = 32-byte Ed25519 private key seed (RFC 8032 terminology)
//!
//! The 3-arity form accepts an existing 32-byte seed and re-derives the
//! public key from it.
//!
//! `ed448` raises `error:notsup` in the DEFAULT build; ring 0.17 does not expose
//! Ed448 (OpenSSL EVP_PKEY_ED448 path). The decline matches OTP behaviour on an
//! OpenSSL build without Ed448 support. With the `c-openssl` feature (ADR 0026)
//! Ed448 is backed by OpenSSL and generates a fresh 57-byte keypair.
//!
//! OTP source: `lib/crypto/c_src/evp.c:evp_generate_key_nif` (Ed25519 arm),
//!             `lib/crypto/src/crypto.erl:generate_key/2,3` (eddsa arm).
//! Backend: `ring::signature::Ed25519KeyPair` + `ring::rand::SystemRandom`.
//!
//! ## ECDH (X25519)
//!
//! `crypto:generate_key(ecdh, x25519)` -> `{PubBin, PrivBin}` where both are
//! raw 32-byte little-endian encodings (RFC 7748). `crypto:compute_key(ecdh,
//! OthersPub, MyPriv, x25519)` -> the raw 32-byte shared secret.
//! Backend: `x25519-dalek` (its raw byte encoding matches OTP byte-for-byte).
//! OTP source: `lib/crypto/c_src/ec.c` (X25519 `EVP_PKEY_X25519` path).
//!
//! ## X448 (safe-Rust default)
//!
//! X448 key generation and agreement use the pure-Rust `x448` crate on every
//! build (`x448_generate` / `x448_compute` below), alongside `x25519-dalek`.
//! Byte-for-byte OTP-verified (`tests/x448_oracle.rs`).
//!
//! ## Optional and deferred types
//!
//! SRP-3, SRP-6, and SRP-6a use the optional OpenSSL backend because OTP's
//! private-exponent operations require constant-time runtime-sized arithmetic.
//! Ed448 uses the optional OpenSSL backend (no stable pure-Rust RFC 8032 signer
//! yet); without `c-openssl` it raises `error:notsup`.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use num_bigint::BigUint;

use crate::hash::{atom_badarg, atom_notsup};
use crate::pubkey::{key_integer_to_biguint, to_rsa_biguint};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_undefined() -> &'static erly_symbols::Atom {
    static ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    ATOM.get_or_init(|| erly_symbols::Atom::from_utf8(b"undefined").expect("ascii"))
}

/// Build a cons-cell list from a `Vec<Term>`.  The list is in order:
/// `head[0] :: head[1] :: ... :: []`.
fn build_list(items: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for item in items.into_iter().rev() {
        acc = Term::cons(item, acc);
    }
    acc
}

/// Build a 2-tuple Term.
fn make_tuple2(a: Term, b: Term) -> Term {
    Term::tuple(vec![a, b])
}

/// Encode a `BigUint` as a big-endian binary `Term`.
fn biguint_to_term(n: &BigUint) -> Term {
    Term::binary(n.to_bytes_be())
}

/// Encode a `BigUint` as a fixed-width big-endian binary `Term`.
/// Pads with leading zeroes to exactly `width` bytes (OTP zero-pads
/// private scalars to the field order size, e.g. 32 for P-256).
fn biguint_to_fixed_term(n: &BigUint, width: usize) -> Term {
    let raw = n.to_bytes_be();
    if raw.len() >= width {
        Term::binary(raw)
    } else {
        let mut padded = vec![0u8; width - raw.len()];
        padded.extend_from_slice(&raw);
        Term::binary(padded)
    }
}

/// Check whether `t` is the atom `undefined`.
fn is_undefined(t: &Term) -> bool {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str() == "undefined",
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Collect flat list helper (shared with pubkey.rs but kept local to avoid
// coupling -- the impl is three lines).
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
// ECDH: secp256r1 (P-256)
// ---------------------------------------------------------------------------

fn ecdh_p256_generate(priv_term: &Term) -> Result<Term, Exception> {
    use p256::SecretKey;

    let sk: SecretKey = if is_undefined(priv_term) {
        use rand::rngs::OsRng;
        SecretKey::random(&mut OsRng)
    } else {
        // OTP accepts a key_integer() of any width and left-pads/reduces to the
        // 32-byte field order (e.g. OpenSSH zero-pads the stored scalar).
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => pad_scalar_be(b, 32)?,
            _ => pad_scalar_be(&key_integer_to_biguint(priv_term)?.to_bytes_be(), 32)?,
        };
        SecretKey::from_slice(&bytes)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
    };

    // Public key: uncompressed SEC1 (04 || X || Y), 65 bytes.
    let pub_key = sk.public_key();
    let encoded = p256::EncodedPoint::from(&pub_key);
    let pub_bytes = encoded.as_bytes().to_vec();

    // Private key: scalar big-endian, zero-padded to 32 bytes (P-256 field order).
    let priv_scalar = BigUint::from_bytes_be(sk.to_bytes().as_slice());
    let priv_term = biguint_to_fixed_term(&priv_scalar, 32);

    Ok(make_tuple2(Term::binary(pub_bytes), priv_term))
}

// ---------------------------------------------------------------------------
// ECDH: secp384r1 (P-384)
// ---------------------------------------------------------------------------

fn ecdh_p384_generate(priv_term: &Term) -> Result<Term, Exception> {
    use p384::SecretKey;

    let sk: SecretKey = if is_undefined(priv_term) {
        use rand::rngs::OsRng;
        SecretKey::random(&mut OsRng)
    } else {
        // OTP accepts a key_integer() of any width and left-pads/reduces to the
        // 48-byte field order. OpenSSH stores the P-384 scalar zero-padded, so
        // the ssh-keygen ecdsa-nistp384 host-key scalar arrives as 49 bytes
        // (a leading 00); reduce it to the field width rather than reject.
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => pad_scalar_be(b, 48)?,
            _ => pad_scalar_be(&key_integer_to_biguint(priv_term)?.to_bytes_be(), 48)?,
        };
        SecretKey::from_slice(&bytes)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
    };

    // Public key: uncompressed SEC1 (04 || X || Y), 97 bytes.
    let pub_key = sk.public_key();
    let encoded = p384::EncodedPoint::from(&pub_key);
    let pub_bytes = encoded.as_bytes().to_vec();

    // Private key: scalar big-endian, zero-padded to 48 bytes (P-384 field order).
    let priv_scalar = BigUint::from_bytes_be(sk.to_bytes().as_slice());
    let priv_term = biguint_to_fixed_term(&priv_scalar, 48);

    Ok(make_tuple2(Term::binary(pub_bytes), priv_term))
}

// ---------------------------------------------------------------------------
// ECDH: secp521r1 (P-521)
// ---------------------------------------------------------------------------

fn ecdh_p521_generate(priv_term: &Term) -> Result<Term, Exception> {
    use p521::SecretKey;

    let sk: SecretKey = if is_undefined(priv_term) {
        use rand::rngs::OsRng;
        SecretKey::random(&mut OsRng)
    } else {
        // P-521 scalars are 66 bytes (521 bits, rounded up). OTP accepts a
        // key_integer() of any width and left-pads to the field-order size;
        // mirror that so a short scalar (e.g. 1) re-derives correctly.
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => pad_scalar_be(b, 66)?,
            _ => pad_scalar_be(&key_integer_to_biguint(priv_term)?.to_bytes_be(), 66)?,
        };
        SecretKey::from_slice(&bytes)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
    };

    // Public key: uncompressed SEC1 (04 || X || Y), 133 bytes.
    let pub_key = sk.public_key();
    let encoded = p521::EncodedPoint::from(&pub_key);
    let pub_bytes = encoded.as_bytes().to_vec();

    // Private key: scalar big-endian, zero-padded to 66 bytes (P-521 field order).
    let priv_scalar = BigUint::from_bytes_be(sk.to_bytes().as_slice());
    let priv_term = biguint_to_fixed_term(&priv_scalar, 66);

    Ok(make_tuple2(Term::binary(pub_bytes), priv_term))
}

fn ecdh_p521_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    use p521::ecdh::diffie_hellman;
    use p521::{PublicKey, SecretKey};

    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };
    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let sk = SecretKey::from_slice(&pad_scalar_be(&priv_bytes, 66)?)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let pk = PublicKey::from_sec1_bytes(&pub_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let shared = diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
    Ok(Term::binary(shared.raw_secret_bytes().to_vec()))
}

// ---------------------------------------------------------------------------
// ECDH / EC keygen: secp256k1 (Koblitz)
// ---------------------------------------------------------------------------

/// Generate or re-derive a secp256k1 EC key pair. secp256k1 has a 32-byte field
/// order (same width as P-256); the public key is the 65-byte uncompressed SEC1
/// point. OTP uses `crypto:generate_key(ecdh, secp256k1)` for EC keygen
/// regardless of whether the key is later used for ECDSA or ECDH.
/// Backend: `k256` 0.13 (production-grade RustCrypto secp256k1).
fn ecdh_k256_generate(priv_term: &Term) -> Result<Term, Exception> {
    use k256::SecretKey;

    let sk: SecretKey = if is_undefined(priv_term) {
        use rand::rngs::OsRng;
        SecretKey::random(&mut OsRng)
    } else {
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => pad_scalar_be(b, 32)?,
            _ => pad_scalar_be(&key_integer_to_biguint(priv_term)?.to_bytes_be(), 32)?,
        };
        SecretKey::from_slice(&bytes)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
    };

    // Public key: uncompressed SEC1 (04 || X || Y), 65 bytes. k256 defaults its
    // `EncodedPoint::from` to the *compressed* form (0x02/0x03 || X, 33 bytes);
    // OTP emits the uncompressed point, so force `false` (uncompressed) to match.
    use k256::elliptic_curve::sec1::ToEncodedPoint;
    let pub_key = sk.public_key();
    let encoded = pub_key.to_encoded_point(false);
    let pub_bytes = encoded.as_bytes().to_vec();

    // Private key: scalar big-endian, zero-padded to 32 bytes.
    let priv_scalar = BigUint::from_bytes_be(sk.to_bytes().as_slice());
    let priv_term = biguint_to_fixed_term(&priv_scalar, 32);

    Ok(make_tuple2(Term::binary(pub_bytes), priv_term))
}

/// Compute the secp256k1 ECDH shared secret: the raw 32-byte X-coordinate of the
/// shared point, matching OTP `crypto:compute_key(ecdh, OthersPub, MyPriv,
/// secp256k1)`.
fn ecdh_k256_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    use k256::ecdh::diffie_hellman;
    use k256::{PublicKey, SecretKey};

    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };
    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let sk = SecretKey::from_slice(&pad_scalar_be(&priv_bytes, 32)?)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let pk = PublicKey::from_sec1_bytes(&pub_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let shared = diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
    Ok(Term::binary(shared.raw_secret_bytes().to_vec()))
}

// ---------------------------------------------------------------------------
// ECDH: X25519 (Curve25519)
// ---------------------------------------------------------------------------

/// Generate or re-derive an X25519 key pair.
///
/// OTP `crypto:generate_key(ecdh, x25519)` returns `{PubBin, PrivBin}` where
/// both are raw 32-byte little-endian encodings (RFC 7748). The 3-arity form
/// accepts an existing 32-byte private key and re-derives the public key.
///
/// x25519-dalek's `StaticSecret::to_bytes()` and `PublicKey::to_bytes()` emit
/// exactly that raw 32-byte encoding, matching OTP byte-for-byte. Verified live
/// against OTP 29.0.1 with the RFC 7748 6.1 test vector (Alice's private key
/// `77076d0a...` -> public `8520f009...`).
///
/// OTP source: `lib/crypto/c_src/ec.c` (X25519 `EVP_PKEY_X25519` path),
///             `lib/crypto/src/crypto.erl:generate_key/2,3` (ecdh arm).
fn x25519_generate(priv_term: &Term) -> Result<Term, Exception> {
    use x25519_dalek::{PublicKey, StaticSecret};

    let secret: StaticSecret = if is_undefined(priv_term) {
        StaticSecret::random_from_rng(rand::rngs::OsRng)
    } else {
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => key_integer_to_biguint(priv_term)?.to_bytes_be(),
        };
        let arr: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        StaticSecret::from(arr)
    };

    // OTP returns the private key as the caller supplied / as generated. The
    // dalek `StaticSecret` does not clamp on storage, so to_bytes() round-trips
    // the supplied seed exactly (matching OTP's priv_roundtrip == true).
    let pub_key = PublicKey::from(&secret);
    let pub_bytes = pub_key.to_bytes().to_vec();
    let priv_bytes = secret.to_bytes().to_vec();

    Ok(make_tuple2(
        Term::binary(pub_bytes),
        Term::binary(priv_bytes),
    ))
}

/// Compute the X25519 ECDH shared secret: `compute_key(ecdh, OthersPub, MyPriv,
/// x25519)`. Returns the raw 32-byte shared secret (RFC 7748). Verified against
/// OTP 29.0.1 with the RFC 7748 6.1 vector (shared secret `4a5d9d5b...`).
///
/// OTP source: `lib/crypto/c_src/ec.c` (X25519 ECDH path).
fn x25519_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    use x25519_dalek::{PublicKey, StaticSecret};

    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(others_pub)?.to_bytes_be(),
    };
    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };

    let pub_arr: [u8; 32] = pub_bytes
        .as_slice()
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let priv_arr: [u8; 32] = priv_bytes
        .as_slice()
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let secret = StaticSecret::from(priv_arr);
    let their_pub = PublicKey::from(pub_arr);
    let shared = secret.diffie_hellman(&their_pub);

    Ok(Term::binary(shared.as_bytes().to_vec()))
}

/// X448 keypair (`crypto:generate_key(ecdh | eddh, x448, PrivIn)`) as raw 56-byte
/// RFC 7748 encodings. Safe-Rust default backend via the `x448` crate.
///
/// The private key is returned exactly as supplied (or freshly generated),
/// UNCLAMPED -- matching OTP/OpenSSL's `raw_private_key`, which stores the scalar
/// unclamped and clamps only at use so `priv_roundtrip == true`. The public key
/// is `X448(priv, basepoint)`; the `x448` crate applies RFC 7748 scalar clamping
/// internally. Verified byte-for-byte against OTP 29.0.1 (`tests/x448_oracle.rs`).
///
/// OTP source: `lib/crypto/c_src/ec.c` (X448 `EVP_PKEY_X448` path).
fn x448_generate(priv_term: &Term) -> Result<Term, Exception> {
    let private: [u8; 56] = if is_undefined(priv_term) {
        use rand::RngCore;
        let mut bytes = [0u8; 56];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        bytes
    } else {
        let bytes = match priv_term.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => key_integer_to_biguint(priv_term)?.to_bytes_be(),
        };
        bytes
            .as_slice()
            .try_into()
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?
    };

    let public = x448::x448(private, x448::X448_BASEPOINT_BYTES)
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;

    Ok(make_tuple2(
        Term::binary(public.to_vec()),
        Term::binary(private.to_vec()),
    ))
}

/// Compute the X448 ECDH shared secret (`crypto:compute_key(ecdh | eddh,
/// OthersPub, MyPriv, x448)`) as the raw 56-byte RFC 7748 output. Safe-Rust
/// default via the `x448` crate: the scalar is clamped internally and a
/// low-order peer point is rejected (`badarg`). Verified against OTP 29.0.1
/// (`tests/x448_oracle.rs`).
///
/// OTP source: `lib/crypto/c_src/ec.c` (X448 ECDH path).
fn x448_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(others_pub)?.to_bytes_be(),
    };
    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };

    let pub_arr: [u8; 56] = pub_bytes
        .as_slice()
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let priv_arr: [u8; 56] = priv_bytes
        .as_slice()
        .try_into()
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let shared = x448::x448(priv_arr, pub_arr)
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
    Ok(Term::binary(shared.to_vec()))
}

/// Compute the P-256 / P-384 ECDH shared secret: the raw X-coordinate of the
/// shared point, big-endian, field-width bytes (32 for P-256, 48 for P-384).
/// Matches OTP `crypto:compute_key(ecdh, OthersPub, MyPriv, secp256r1|secp384r1)`
/// which returns the 32/48-byte X-coordinate.
///
/// OTP source: `lib/crypto/c_src/ec.c` (`ECDH_compute_key` -> X-coordinate).
fn ecdh_p256_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    use p256::ecdh::diffie_hellman;
    use p256::{PublicKey, SecretKey};

    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };
    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let sk = SecretKey::from_slice(&pad_scalar_be(&priv_bytes, 32)?)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let pk = PublicKey::from_sec1_bytes(&pub_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let shared = diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
    Ok(Term::binary(shared.raw_secret_bytes().to_vec()))
}

fn ecdh_p384_compute(others_pub: &Term, my_priv: &Term) -> Result<Term, Exception> {
    use p384::ecdh::diffie_hellman;
    use p384::{PublicKey, SecretKey};

    let priv_bytes = match my_priv.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(my_priv)?.to_bytes_be(),
    };
    let pub_bytes = match others_pub.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let sk = SecretKey::from_slice(&pad_scalar_be(&priv_bytes, 48)?)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let pk = PublicKey::from_sec1_bytes(&pub_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    let shared = diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
    Ok(Term::binary(shared.raw_secret_bytes().to_vec()))
}

/// Normalise a big-endian scalar to exactly `width` bytes.
///
/// OTP/OpenSSL parse the `key_integer()` private scalar as a bignum (`BN_bin2bn`
/// in `ec.c`), so the *value* matters, not the encoding width: a scalar that is
/// short (e.g. `<<1>>`) is left-padded, and an over-width scalar whose extra
/// leading bytes are zero (e.g. OpenSSH stores the P-384 scalar zero-padded to
/// 49 bytes) reduces to the field width. Only a scalar whose *significant* bytes
/// exceed the field width is a bad key (OTP raises
/// `{badarg, "Couldn't get peer priv key bytes"}` -> DREAM `badarg`).
fn pad_scalar_be(scalar: &[u8], width: usize) -> Result<Vec<u8>, Exception> {
    // Strip leading zero bytes; the value is what OTP keys on.
    let significant = {
        let first_nonzero = scalar.iter().position(|&b| b != 0).unwrap_or(scalar.len());
        &scalar[first_nonzero..]
    };
    if significant.len() > width {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let mut padded = vec![0u8; width - significant.len()];
    padded.extend_from_slice(significant);
    Ok(padded)
}

// ---------------------------------------------------------------------------
// RSA key generation
// ---------------------------------------------------------------------------

fn rsa_generate(params: &Term) -> Result<Term, Exception> {
    // params = {ModulusSizeBits, PublicExponent}
    let (modulus_bits, pub_exp_bn) = match params.view() {
        ReprView::Tuple(parts) if parts.len() == 2 => {
            let bits = match parts[0].view() {
                ReprView::Int(i) if i > 0 => i as usize,
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            let exp_bn = key_integer_to_biguint(&parts[1])?;
            (bits, exp_bn)
        }
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    // Minimum key size guard matching OTP: rsa.c bails on < 256 bits.
    if modulus_bits < 256 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let rsa_exp = to_rsa_biguint(&pub_exp_bn);

    let mut priv_key =
        rsa::RsaPrivateKey::new_with_exp(&mut rand::rngs::OsRng, modulus_bits, &rsa_exp)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    // Ensure CRT parameters are precomputed (so we can build the 8-element list).
    let _ = priv_key.precompute();

    use rsa::traits::{PrivateKeyParts, PublicKeyParts};

    let e = biguint_to_term(&from_rsa_biguint(priv_key.e()));
    let n = biguint_to_term(&from_rsa_biguint(priv_key.n()));
    let d = biguint_to_term(&from_rsa_biguint(priv_key.d()));

    // Public key list: [E, N]
    let pub_list = build_list(vec![e.clone(), n.clone()]);

    // Private key list: [E, N, D, P1, P2, E1, E2, C]  (CRT form)
    // or [E, N, D] when precompute failed (which should not happen with a freshly
    // generated key from new_with_exp, but guarded defensively).
    let primes = priv_key.primes();
    let priv_list = if primes.len() >= 2 && priv_key.dp().is_some() {
        let p1 = biguint_to_term(&from_rsa_biguint(&primes[0]));
        let p2 = biguint_to_term(&from_rsa_biguint(&primes[1]));
        let e1 = biguint_to_term(&from_rsa_biguint(priv_key.dp().expect("dp present")));
        let e2 = biguint_to_term(&from_rsa_biguint(priv_key.dq().expect("dq present")));
        // qinv from the rsa crate is a BigInt (can be negative for internal
        // representation); convert via absolute-value big-endian bytes.
        let qinv_bi = priv_key.qinv().expect("qinv present");
        // qinv is the CRT coefficient: always positive for a valid RSA key.
        // to_biguint() on a negative BigInt would fail, but that should not
        // occur with a freshly-generated key.  If it does, produce zero bytes
        // (the private-key will be invalid, but we do not panic on a BIF).
        let qinv_bytes = qinv_bi.to_biguint().unwrap_or_default().to_bytes_be();
        let c = Term::binary(qinv_bytes);
        build_list(vec![e, n, d, p1, p2, e1, e2, c])
    } else {
        build_list(vec![e, n, d])
    };

    Ok(make_tuple2(pub_list, priv_list))
}

/// Convert an `rsa::BigUint` (num-bigint-dig) back to a `num_bigint::BigUint`
/// (num-bigint 0.4) by going through bytes.
fn from_rsa_biguint(n: &rsa::BigUint) -> BigUint {
    BigUint::from_bytes_be(&n.to_bytes_be())
}

// ---------------------------------------------------------------------------
// DH key generation
// ---------------------------------------------------------------------------

fn dh_generate(params: &Term, priv_term: &Term) -> Result<Term, Exception> {
    // params = [P, G] or {P, G}
    let (p_bn, g_bn) = parse_dh_params(params)?;

    // Private exponent: given or random.
    let x_bn: BigUint = if is_undefined(priv_term) {
        // Random x in [2, p-2].  OTP uses a random private key of the same
        // bit-width as p by default (dh_generate_key_nif, len=0 path).
        // We generate a random value of equal byte-width and reduce mod (p-3),
        // then add 2 to ensure x >= 2 and x <= p-2.
        use rand::RngCore;
        let p_bytes = p_bn.to_bytes_be();
        let bit_len = p_bytes.len();
        let mut buf = vec![0u8; bit_len];
        rand::rngs::OsRng.fill_bytes(&mut buf);
        let raw = BigUint::from_bytes_be(&buf);
        // p must be >= 5 for safe x range; enforced by key-size guard below.
        let range = &p_bn - BigUint::from(3u32); // p - 3
        raw % &range + BigUint::from(2u32)
    } else {
        key_integer_to_biguint(priv_term)?
    };

    // Sanity: p must be at least 5.
    if p_bn < BigUint::from(5u32) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    // Public value: y = g^x mod p.
    let y_bn = g_bn.modpow(&x_bn, &p_bn);

    Ok(make_tuple2(biguint_to_term(&y_bn), biguint_to_term(&x_bn)))
}

fn parse_dh_params(params: &Term) -> Result<(BigUint, BigUint), Exception> {
    // Accept both list `[P, G]` and tuple `{P, G}` forms.
    let items = collect_list(params)?;
    if items.len() < 2 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let p = key_integer_to_biguint(&items[0])?;
    let g = key_integer_to_biguint(&items[1])?;
    Ok((p, g))
}

/// Compute the classic Diffie-Hellman shared secret:
/// `compute_key(dh, OthersPublic, MyPrivate, [P, G])` -> `OthersPublic^MyPrivate
/// mod P`, returned as a big-endian binary.
///
/// OTP `dh_compute_key_nif` runs `DH_compute_key`, which yields the big-endian
/// shared value with no fixed-width left-padding (a short result keeps its
/// natural length) -- `BigUint::to_bytes_be` matches that. The `G` element of
/// the params is unused for the agreement step (only `P` matters) but is
/// accepted to mirror OTP's `[P, G]` param shape.
///
/// OTP source: `lib/crypto/c_src/dh.c:dh_compute_key_nif`,
///             `lib/crypto/src/crypto.erl:compute_key/4` (dh arm).
fn dh_compute(others_pub: &Term, my_priv: &Term, params: &Term) -> Result<Term, Exception> {
    let (p_bn, _g_bn) = parse_dh_params(params)?;
    if p_bn < BigUint::from(2u32) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    let y_bn = key_integer_to_biguint(others_pub)?;
    let x_bn = key_integer_to_biguint(my_priv)?;
    let secret = y_bn.modpow(&x_bn, &p_bn);
    Ok(biguint_to_term(&secret))
}

// ---------------------------------------------------------------------------
// EdDSA: Ed25519
// ---------------------------------------------------------------------------

/// Generate or re-derive an Ed25519 key pair.
///
/// When `priv_term` is `undefined`, a fresh 32-byte random seed is generated
/// via `ring::rand::SystemRandom`.  The public key is derived from the seed
/// via `ring::signature::Ed25519KeyPair::from_seed_unchecked`.
///
/// When `priv_term` is a binary (or key_integer), it must be exactly 32 bytes
/// (the RFC 8032 private-key seed).  The public key is re-derived from it.
///
/// Returns `{PublicKey, PrivateKey}` where both are 32-byte binaries.
///
/// OTP source: `lib/crypto/c_src/evp.c:evp_generate_key_nif` (Ed25519 arm),
///             `lib/crypto/src/crypto.erl:generate_key/2,3`.
fn eddsa_ed25519_generate(priv_term: &Term) -> Result<Term, Exception> {
    use ring::rand::SecureRandom;
    use ring::signature::{Ed25519KeyPair, KeyPair as _};

    let seed_bytes: Vec<u8> = if is_undefined(priv_term) {
        let rng = ring::rand::SystemRandom::new();
        let mut seed = vec![0u8; 32];
        rng.fill(&mut seed)
            .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
        seed
    } else {
        match priv_term.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => key_integer_to_biguint(priv_term)?.to_bytes_be(),
        }
    };

    if seed_bytes.len() != 32 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let key_pair = Ed25519KeyPair::from_seed_unchecked(&seed_bytes)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let pub_bytes = key_pair.public_key().as_ref().to_vec();
    let priv_bytes = seed_bytes;

    Ok(make_tuple2(
        Term::binary(pub_bytes),
        Term::binary(priv_bytes),
    ))
}

// ---------------------------------------------------------------------------
// Shared dispatch
// ---------------------------------------------------------------------------

/// Big-endian scalar for the OpenSSL-backed ECDH curves: `undefined` -> `None`
/// (generate fresh), a binary or integer -> `Some(bytes)` (re-derive).
fn ecdh_priv_scalar(priv_in: &Term) -> Result<Option<Vec<u8>>, Exception> {
    if is_undefined(priv_in) {
        return Ok(None);
    }
    Ok(Some(match priv_in.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => key_integer_to_biguint(priv_in)?.to_bytes_be(),
    }))
}

/// Ed448 seed for the OpenSSL-backed generate: `undefined` -> `None`, a binary
/// 57-byte private -> `Some`. A non-binary private is a bad argument.
fn ed448_seed(priv_in: &Term) -> Result<Option<Vec<u8>>, Exception> {
    if is_undefined(priv_in) {
        return Ok(None);
    }
    match priv_in.view() {
        ReprView::Binary(b) => Ok(Some(b.to_vec())),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// Big-endian bytes of the DSA domain params `[P, Q, G]` (three elements).
fn dss_params(params: &Term) -> Result<Vec<Vec<u8>>, Exception> {
    let items = collect_list(params)?;
    if items.len() < 3 {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }
    items
        .iter()
        .take(3)
        .map(|t| Ok(key_integer_to_biguint(t)?.to_bytes_be()))
        .collect()
}

fn dispatch_generate_key(
    type_term: &Term,
    params: &Term,
    priv_in: &Term,
) -> Result<Term, Exception> {
    let type_atom = match type_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match type_atom.as_str() {
        "ecdh" => {
            let curve = match params.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            match curve.as_str() {
                "secp256r1" | "prime256v1" => ecdh_p256_generate(priv_in),
                "secp384r1" => ecdh_p384_generate(priv_in),
                "secp521r1" => ecdh_p521_generate(priv_in),
                "secp256k1" => ecdh_k256_generate(priv_in),
                "x25519" => x25519_generate(priv_in),
                // X448 is a safe-Rust default (the `x448` crate), alongside x25519.
                "x448" => x448_generate(priv_in),
                // Brainpool + binary (sect*/c2*) curves are closed by the
                // optional OpenSSL C backend when `c-openssl` is on (ADR 0026);
                // the default build gets `Ok(None)` and keeps `notsup`.
                other => match crate::backend::ecdh_generate(
                    other,
                    ecdh_priv_scalar(priv_in)?.as_deref(),
                )? {
                    Some((pub_bytes, priv_bytes)) => Ok(make_tuple2(
                        Term::binary(pub_bytes),
                        Term::binary(priv_bytes),
                    )),
                    None => Err(Exception::error(Term::atom(atom_notsup().clone()))),
                },
            }
        }
        "eddsa" => {
            let curve = match params.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            match curve.as_str() {
                "ed25519" => eddsa_ed25519_generate(priv_in),
                // Ed448: ring 0.17 does not expose EVP_PKEY_ED448. Closed by the
                // optional OpenSSL C backend when `c-openssl` is on (ADR 0026);
                // default build -> notsup.
                "ed448" => {
                    let (pub_bytes, priv_bytes) =
                        crate::backend::ed448_generate(ed448_seed(priv_in)?.as_deref())?;
                    Ok(make_tuple2(
                        Term::binary(pub_bytes),
                        Term::binary(priv_bytes),
                    ))
                }
                _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
            }
        }
        // eddh (OTP 29): Edwards-curve Diffie-Hellman keygen. The math is
        // identical to `ecdh` over the same Montgomery curve -- eddh/x25519 and
        // ecdh/x25519 interoperate byte-for-byte (RFC 7748), so x25519 reuses the
        // default x25519-dalek backend and x448 reuses the default `x448`-crate
        // backend, exactly as ecdh/x448 does. OTP's `crypto.erl` defines eddh
        // only for x25519/x448, so any other curve atom (or a non-atom) matches
        // no clause and raises `function_clause`.
        "eddh" => {
            let curve = match params.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(Exception::function_clause_no_interner()),
            };
            match curve.as_str() {
                "x25519" => x25519_generate(priv_in),
                "x448" => x448_generate(priv_in),
                _ => Err(Exception::function_clause_no_interner()),
            }
        }
        "rsa" => {
            // OTP only defines the RSA 3-arity clause for `PrivKeyIn = undefined`
            // (`crypto:generate_key(rsa, {ModulusSize, PublicExponent}, undefined)`,
            // lib/crypto/src/crypto.erl). Any other third argument matches no
            // clause and raises `function_clause`. The `/2` BIF passes
            // `undefined`, so it always proceeds; only `/3` with a non-undefined
            // PrivKeyIn hits this guard.
            if !is_undefined(priv_in) {
                return Err(Exception::function_clause_no_interner());
            }
            rsa_generate(params)
        }
        "dh" => dh_generate(params, priv_in),
        "srp" => crate::srp::generate(params, priv_in),
        // ML-KEM (FIPS 203 post-quantum KEM). OTP's `generate_key(Type, [],
        // PrivKey)` clause dispatches mlkem512/768/1024 to evp_generate_key_nif;
        // `Params` is `[]` and the keypair is freshly generated (PrivKeyIn is
        // ignored, matching OTP's randomized keygen). See `mlkem.rs`.
        "mlkem512" | "mlkem768" | "mlkem1024" => {
            crate::mlkem::dispatch_generate(type_atom.as_str(), params)
        }
        // ML-DSA (FIPS 204 post-quantum signature). Same `generate_key(Type, [],
        // PrivKey)` clause as ML-KEM: `Params` is `[]`, keypair freshly
        // generated (PrivKeyIn ignored). See `mldsa.rs`.
        "mldsa44" | "mldsa65" | "mldsa87" => crate::mldsa::dispatch_generate(type_atom.as_str()),
        // DSA/DSS keygen over domain params `[P, Q, G]` -- optional OpenSSL C
        // backend (ADR 0026); default build -> notsup. OTP source:
        // lib/crypto/c_src/dh.c / evp.c (DSA generate path).
        "dss" => {
            let pqg = dss_params(params)?;
            let (pub_bytes, priv_bytes) = crate::backend::dss_generate(&pqg[0], &pqg[1], &pqg[2])?;
            Ok(make_tuple2(
                Term::binary(pub_bytes),
                Term::binary(priv_bytes),
            ))
        }
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

// ---------------------------------------------------------------------------
// BIF bodies
// ---------------------------------------------------------------------------

/// `crypto:generate_key(Type, Params) -> {Public, Private}`
///
/// Generates a fresh key pair for the given algorithm type.
///
/// OTP source: `lib/crypto/src/crypto.erl:generate_key/2`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "generate_key", arity = 2, cost = 200)]
pub fn bif_generate_key_2(type_term: Term, params: Term) -> Result<Term, Exception> {
    let undef = Term::atom(atom_undefined().clone());
    dispatch_generate_key(&type_term, &params, &undef)
}

/// `crypto:generate_key(Type, Params, PrivateKey) -> {Public, Private}`
///
/// Re-derives or generates a key pair. For ECDH/DH, `PrivateKey` may be
/// an existing scalar (bytes or integer) to re-derive the public key from.
/// For RSA, `PrivateKey` must be `undefined` (OTP only supports fresh RSA
/// key generation).
///
/// OTP source: `lib/crypto/src/crypto.erl:generate_key/3`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "generate_key", arity = 3, cost = 200)]
pub fn bif_generate_key_3(type_term: Term, params: Term, priv_in: Term) -> Result<Term, Exception> {
    dispatch_generate_key(&type_term, &params, &priv_in)
}

/// `crypto:compute_key(Type, OthersPublicKey, MyPrivateKey, Params) -> SharedSecret`
///
/// Shared-secret derivation:
/// - `Type = ecdh`, `Params` = curve atom: `x25519` (raw 32-byte secret),
///   `secp256r1`/`prime256v1` (32-byte X-coord), `secp384r1` (48-byte X-coord),
///   or `secp521r1` (66-byte X-coord).
/// - `Type = dh`, `Params` = `[P, G]`: classic Diffie-Hellman, returns
///   `OthersPublic^MyPrivate mod P` as a big-endian binary.
/// - `Type = eddh`, `Params` = curve atom `x25519` (raw 32-byte secret) or
///   `x448` (raw 56-byte secret via the safe-Rust `x448` crate). Byte-identical
///   to the matching `ecdh` curve.
///
/// Other types/curves raise `error:notsup`.
///
/// OTP source: `lib/crypto/src/crypto.erl:compute_key/4`,
///             `lib/crypto/c_src/ec.c` (`ecdh_compute_key_nif`),
///             `lib/crypto/c_src/dh.c` (`dh_compute_key_nif`).
#[dreamvm_bif_macro::bif(module = "crypto", name = "compute_key", arity = 4, cost = 200)]
pub fn bif_compute_key_4(
    type_term: Term,
    others_pub: Term,
    my_priv: Term,
    params: Term,
) -> Result<Term, Exception> {
    let type_atom = match type_term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    match type_atom.as_str() {
        // DH: Params is `[P, G]`, not a curve atom.
        "dh" => dh_compute(&others_pub, &my_priv, &params),
        "srp" => crate::srp::compute(&others_pub, &my_priv, &params),
        // eddh: Edwards-curve DH shared-secret derivation. Byte-identical to the
        // `ecdh` path over the same curve (eddh/x25519 == ecdh/x25519, RFC 7748).
        // x448 uses the safe-Rust `x448`-crate default backend; any other curve
        // is `function_clause`, matching OTP's `crypto.erl`.
        "eddh" => {
            let curve = match params.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(Exception::function_clause_no_interner()),
            };
            match curve.as_str() {
                "x25519" => x25519_compute(&others_pub, &my_priv),
                "x448" => x448_compute(&others_pub, &my_priv),
                _ => Err(Exception::function_clause_no_interner()),
            }
        }
        "ecdh" => {
            let curve = match params.view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            match curve.as_str() {
                "x25519" => x25519_compute(&others_pub, &my_priv),
                "secp256r1" | "prime256v1" => ecdh_p256_compute(&others_pub, &my_priv),
                "secp384r1" => ecdh_p384_compute(&others_pub, &my_priv),
                "secp521r1" => ecdh_p521_compute(&others_pub, &my_priv),
                "secp256k1" => ecdh_k256_compute(&others_pub, &my_priv),
                "x448" => x448_compute(&others_pub, &my_priv),
                // Brainpool + binary curves via the optional OpenSSL C backend
                // (ADR 0026); default build -> notsup.
                other => {
                    let others_bytes = match others_pub.view() {
                        ReprView::Binary(b) => b.to_vec(),
                        _ => key_integer_to_biguint(&others_pub)?.to_bytes_be(),
                    };
                    let priv_bytes = match my_priv.view() {
                        ReprView::Binary(b) => b.to_vec(),
                        _ => key_integer_to_biguint(&my_priv)?.to_bytes_be(),
                    };
                    match crate::backend::ecdh_compute(other, &others_bytes, &priv_bytes)? {
                        Some(ss) => Ok(Term::binary(ss)),
                        None => Err(Exception::error(Term::atom(atom_notsup().clone()))),
                    }
                }
            }
        }
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}
