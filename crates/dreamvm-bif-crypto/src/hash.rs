//! Digest helpers retained for cryptographic key and certificate operations.
//!
//! OTP `crypto.beam` owns the public one-shot hash and XOF wrappers. The
//! selected private hash NIFs use the streaming digest state; the helpers here
//! serve key, MAC, and certificate code until those producers are cut over.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::borrow::Cow;
use std::sync::OnceLock;

use blake2::{Blake2b512, Blake2s256};
use digest::Digest;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use md4::Md4;
use md5::Md5;
use ring::digest as ring_digest;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha384, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};
use sm3::Sm3;

// ---------------------------------------------------------------------------
// Cached atoms
// ---------------------------------------------------------------------------

pub(crate) fn atom_notsup() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"notsup").expect("notsup is valid ASCII"))
}

pub(crate) fn atom_badarg() -> &'static Atom {
    static ATOM: OnceLock<Atom> = OnceLock::new();
    ATOM.get_or_init(|| Atom::from_utf8(b"badarg").expect("badarg is valid ASCII"))
}

// ---------------------------------------------------------------------------
// Helper: flatten an iodata() term into a flat byte vector or raise badarg
// ---------------------------------------------------------------------------

/// Flatten an OTP `iodata()` term into a flat byte vector.
///
/// `crypto:hash/2`, `crypto:mac/4`, and `crypto:hash_update/2` all accept
/// `iodata()` (a binary, or an arbitrarily nested `iolist()` of bytes and
/// binaries). The OTP Erlang wrappers normalise via `iolist_to_binary/1`
/// before dispatching to the NIF (`lib/crypto/src/crypto.erl:1068` for
/// `hash/2`, `:1090` for `hash_xof/3`, `:1130` for `hash_update/2`, `:1231`
/// for `mac/4`'s key). The NIF layer also inspects iolists natively via
/// `enif_inspect_iolist_as_binary` (`lib/crypto/c_src/hash.c:117,221`).
///
/// `iodata()` grammar (per `erlang:iolist_to_binary/1`): a `binary()` is
/// iodata; an `iolist()` is a (possibly improper) list whose elements are
/// each a `byte()` (`0..255`), a `binary()`, or a nested `iolist()`, and
/// whose tail is `[]`, a `binary()`, or a further `iolist()`. Anything
/// outside this grammar (a non-byte integer, an atom, a float, a tuple,
/// etc.) raises `error:badarg`, matching `iolist_to_binary/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub(crate) fn flatten_iodata(term: &Term) -> Result<Cow<'_, [u8]>, Exception> {
    match term.view() {
        // Fast path: a single contiguous `binary()` is the overwhelmingly common
        // crypto-payload shape (e.g. a 1 MiB binary passed in one piece). Borrow
        // its byte backing instead of copying it into a fresh `Vec` -- the term
        // outlives the BIF call, so the slice is valid for the whole body. This
        // mirrors `dreamvm-bif-jiffy`'s `decode_input_bytes` and the zero-copy
        // `DecodeRef for &[u8]` in `dreamvm-nif`. A non-byte-aligned bitstring is
        // `ReprView::BitBinary`, not `Binary`, so it correctly falls through to
        // `badarg` below (`iolist_to_binary/1` rejects it).
        ReprView::Binary(v) => Ok(Cow::Borrowed(v)),
        // Genuine multi-segment iodata (an iolist, possibly improper) is
        // flattened into an owned buffer.
        ReprView::Nil | ReprView::Cons(_, _) => {
            let mut out = Vec::new();
            append_iolist(term, &mut out)?;
            Ok(Cow::Owned(out))
        }
        _ => Err(badarg()),
    }
}

/// Walk an `iolist()` (a `Nil`-or-`Cons` spine), appending element bytes.
/// The list may be improper: a non-`Nil` tail must itself be a `binary()` or
/// a further `iolist()` (`iolist_to_binary/1` semantics).
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mut cursor = list;
    loop {
        match cursor.view() {
            ReprView::Nil => return Ok(()),
            ReprView::Cons(cell_h, cell_t) => {
                let (head, tail) = (cell_h, cell_t);
                append_iolist_elem(head, out)?;
                cursor = tail;
            }
            // Improper tail: a binary or nested iolist is allowed.
            ReprView::Binary(v) => {
                out.extend_from_slice(v);
                return Ok(());
            }
            _ => return Err(badarg()),
        }
    }
}

/// Append a single `iolist()` element: a `byte()`, a `binary()`, or a nested
/// `iolist()`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn append_iolist_elem(elem: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    match elem.view() {
        ReprView::Int(n) if (0..=255).contains(&n) => {
            out.push(n as u8);
            Ok(())
        }
        ReprView::Binary(v) => {
            out.extend_from_slice(v);
            Ok(())
        }
        ReprView::Nil | ReprView::Cons(_, _) => append_iolist(elem, out),
        _ => Err(badarg()),
    }
}

/// Build a fresh `error:badarg` exception.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

/// Compute a fixed-length digest by OTP algorithm-atom name for the
/// ECDSA/RSA plaintext-hash and certificate paths.
///
/// Returns the digest bytes for recognised algorithms, including OTP's
/// default widths for SHAKE128 and SHAKE256, or `None` for an unknown atom.
///
/// Key and certificate callers map `None` to the error class their context
/// requires, including ECDSA's `badarg` for an unknown digest type.
pub(crate) fn digest_fixed(algo: &str, bytes: &[u8]) -> Option<Vec<u8>> {
    let out = match algo {
        // ring-backed SHA-1. The canonical (and only) OTP atom is `sha`; OTP
        // rejects the `sha1` atom with error:badarg "Bad digest type"
        // (`lib/crypto/c_src/hash.c:111`). Callers that take a user-supplied
        // digest atom reject `sha1` before reaching here.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha1 path.
        "sha" => {
            let d = ring_digest::digest(&ring_digest::SHA1_FOR_LEGACY_USE_ONLY, bytes);
            d.as_ref().to_vec()
        }
        // SHA-2 family via sha2 crate (ring only exposes 256 and 512).
        // OTP: lib/crypto/c_src/hash.c, EVP_sha224 path. OTP 24+.
        "sha224" => Sha224::digest(bytes).to_vec(),
        // ring-backed SHA-256.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha256 path.
        "sha256" => {
            let d = ring_digest::digest(&ring_digest::SHA256, bytes);
            d.as_ref().to_vec()
        }
        // SHA-384 via sha2 crate (ring exposes 256/512 only).
        // OTP: lib/crypto/c_src/hash.c, EVP_sha384 path.
        "sha384" => Sha384::digest(bytes).to_vec(),
        // ring-backed SHA-512.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512 path.
        "sha512" => {
            let d = ring_digest::digest(&ring_digest::SHA512, bytes);
            d.as_ref().to_vec()
        }
        // SHA-512/224 truncation. OTP 24+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512_224 path.
        "sha512_224" => Sha512_224::digest(bytes).to_vec(),
        // SHA-512/256 truncation. OTP 24+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha512_256 path.
        "sha512_256" => Sha512_256::digest(bytes).to_vec(),
        // SHA-3 family via sha3 crate (NIST FIPS 202). OTP 26+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sha3_224 path.
        "sha3_224" => Sha3_224::digest(bytes).to_vec(),
        "sha3_256" => Sha3_256::digest(bytes).to_vec(),
        "sha3_384" => Sha3_384::digest(bytes).to_vec(),
        "sha3_512" => Sha3_512::digest(bytes).to_vec(),
        // RIPEMD-160.
        // OTP: lib/crypto/c_src/hash.c, EVP_ripemd160 path.
        "ripemd160" => Ripemd160::digest(bytes).to_vec(),
        // SM3 (Chinese national standard GM/T 0004-2012). OTP 25+.
        // OTP: lib/crypto/c_src/hash.c, EVP_sm3 path.
        "sm3" => Sm3::digest(bytes).to_vec(),
        // md-5 crate: RustCrypto compatible, same bytes as OpenSSL MD5.
        // OTP: lib/crypto/c_src/hash.c, EVP_md5 path.
        "md5" => Md5::digest(bytes).to_vec(),
        // md4 crate: RustCrypto digest-0.10-compatible MD4 (RFC 1320).
        // OTP: lib/crypto/c_src/hash.c, EVP_md4 path.
        // Deprecated in OTP 24+ but still present in the OTP crypto library.
        "md4" => Md4::digest(bytes).to_vec(),
        // BLAKE2b-512 and BLAKE2s-256.
        // OTP: lib/crypto/src/crypto.erl, -type blake2() :: blake2b | blake2s.
        // OTP 22+: lib/crypto/c_src/hash.c EVP_blake2b512 / EVP_blake2s256.
        // blake2 crate (RustCrypto): Blake2b512 = 64-byte output,
        //   Blake2s256 = 32-byte output (matching OpenSSL EVP defaults).
        "blake2b" => Blake2b512::digest(bytes).to_vec(),
        "blake2s" => Blake2s256::digest(bytes).to_vec(),
        // SHAKE128/256 via crypto:hash/2: OTP 29.0.5 accepts these atoms in
        // hash/2 (not just hash_xof/3) and returns a default-length digest:
        //   crypto:hash(shake128, Data) -> 16 bytes  (= hash_xof(shake128, D, 128))
        //   crypto:hash(shake256, Data) -> 32 bytes  (= hash_xof(shake256, D, 256))
        // OTP source: lib/crypto/c_src/hash.c; OpenSSL EVP_shake128 / EVP_shake256
        // use EVP_DigestFinalXOF with a fixed output length equal to the security
        // parameter when called from the non-XOF path (128-bit / 256-bit).
        // Probed live against OTP 29.0.5 (mise-pinned):
        //   crypto:hash(shake128, <<"abc">>) = <<0x58,0x81,...>> (16 bytes)
        //   crypto:hash(shake256, <<"abc">>) = <<0x48,0x33,...>> (32 bytes)
        // Both are in crypto:supports(hashs) in OTP 29.0.5.
        "shake128" => {
            use sha3::digest::ExtendableOutput;
            use sha3::digest::Update;
            let mut hasher = Shake128::default();
            Update::update(&mut hasher, bytes);
            hasher.finalize_boxed(16).to_vec()
        }
        "shake256" => {
            use sha3::digest::ExtendableOutput;
            use sha3::digest::Update;
            let mut hasher = Shake256::default();
            Update::update(&mut hasher, bytes);
            hasher.finalize_boxed(32).to_vec()
        }
        // Any other unrecognised atom yields None -- the caller decides the class.
        _ => return None,
    };
    Some(out)
}
