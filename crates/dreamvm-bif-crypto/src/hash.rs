//! `crypto:hash/2` and `crypto:hash_xof/3`: one-shot hash over a binary.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:hash(sha256, <<"abc">>) -> <<...32 bytes...>>
//! crypto:hash_xof(shake128, <<"abc">>, 32) -> <<...32 bytes...>>
//! crypto:hash(unknown_algo, <<"abc">>) -> raises structured error:badarg
//! ```
//!
//! OTP raises a structured `error:badarg` for an unknown digest atom.
//! The Erlang wrapper `hash/2` calls the `hash_nif/3` native leaf; `hash_xof/3`
//! calls `hash_xof_nif/4`.
//!
//! SHAKE128/256 are "extendable output functions" (XOFs): they do not have a
//! fixed output length. In OTP they are accessible via `crypto:hash_xof/3`, not
//! `crypto:hash/2`. DREAM mirrors this distinction.
//!
//! ## Algorithm support
//!
//! | OTP atom       | Backend      | Notes                                      |
//! |----------------|--------------|--------------------------------------------|
//! | `sha`          | `ring`       | SHA-1; the only OTP atom                   |
//! | `sha224`       | `sha2`       | SHA-2 family; ring exposes 256/512 only    |
//! | `sha256`       | `ring`       | SHA-2 family                               |
//! | `sha384`       | `sha2`       | SHA-2 family                               |
//! | `sha512`       | `ring`       | SHA-2 family                               |
//! | `sha512_224`   | `sha2`       | SHA-512/224 truncation; OTP 24+            |
//! | `sha512_256`   | `sha2`       | SHA-512/256 truncation; OTP 24+            |
//! | `sha3_224`     | `sha3`       | NIST FIPS 202                              |
//! | `sha3_256`     | `sha3`       | NIST FIPS 202                              |
//! | `sha3_384`     | `sha3`       | NIST FIPS 202                              |
//! | `sha3_512`     | `sha3`       | NIST FIPS 202                              |
//! | `ripemd160`    | `ripemd`     | RIPEMD-160                                 |
//! | `sm3`          | `sm3`        | GM/T 0004-2012; OTP 25+                    |
//! | `md5`          | `md-5`       | MD5 (legacy; still TLS-required)           |
//! | `md4`          | `md4`        | MD4 (deprecated OTP 24+; RFC 1320)         |
//! | `shake128`     | `sha3`       | XOF; hash/2 gives 16-byte default; hash_xof/3 for custom length |
//! | `shake256`     | `sha3`       | XOF; hash/2 gives 32-byte default; hash_xof/3 for custom length |
//!
//! The `sha`/`sha256`/`sha512` atoms, `sha224`/`sha384`/`sha512_224`/
//! `sha512_256` truncations, `sha3_*` and the SHAKE XOFs, `ripemd160`,
//! `sm3` (OTP 25+), `md5`, and `md4` are all backed by the listed RustCrypto
//! crate or `ring`.

use std::borrow::Cow;
use std::sync::OnceLock;

use blake2::{Blake2b512, Blake2s256};
use digest::Digest;
use dreamvm_error::Exception;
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
fn badarg() -> Exception {
    Exception::error(Term::atom(atom_badarg().clone()))
}

// ---------------------------------------------------------------------------
// Public BIF body: crypto:hash/2
// ---------------------------------------------------------------------------

/// `crypto:hash(Algorithm, Binary) -> Binary`
///
/// OTP source: `lib/crypto/src/crypto.erl:hash/2`
/// C NIF:      `lib/crypto/c_src/hash.c:engine_hash_nif`
///
/// Note: SHAKE128/SHAKE256 are XOF algorithms with variable-length output. OTP
///       exposes them in both `crypto:hash/2` (with a default output length: 16
///       bytes for shake128, 32 bytes for shake256) and `crypto:hash_xof/3`
///       (caller-specified length). DREAM mirrors this -- see `digest_fixed`.
///
/// # Errors
///
/// Raises `error:badarg` if the second argument is not a binary.
/// Raises a structured `error:badarg` if the algorithm atom is not recognised.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash", arity = 2, cost = 10)]
pub fn bif_hash_2(algo: Term, data: Term) -> Result<Term, Exception> {
    let data_bytes = flatten_iodata(&data)?;
    let bytes = data_bytes.as_ref();

    let algo_name = match algo.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        // Algorithm is not an atom at all.
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    // The atom `sha1` is NOT a valid OTP crypto algorithm name -- the canonical
    // SHA-1 atom is `sha`. OTP's C digest decoder registers only `sha`, so
    // `crypto:hash(sha1, _)` raises `error:badarg` "Bad digest type"
    // (`lib/crypto/c_src/hash.c:111`; probed live against OTP 29.0.5). DREAM
    // formerly accepted `sha1` as an alias -- a BEAM-compat divergence (it
    // changes the observable result on an input OTP rejects), now removed.
    if algo_name == "sha1" {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    // `digest_fixed` handles all supported atoms including shake128/shake256
    // (which produce 16 / 32-byte defaults in hash/2, matching OTP 29.0.5).
    // Any unrecognised atom returns None and maps to badarg here.
    //
    // OTP 29.0.5: `crypto:hash(unknown_foo, <<>>)` raises
    // `error:{badarg,{"hash.c",111},"Bad digest type"}` -- the reason atom is
    // `badarg`, NOT `notsup`. Probed live against OTP 29.0.5.
    // OTP source: `lib/crypto/c_src/hash.c:111`, get_digest_type()
    // "EVP_get_digestbyname returned NULL" -> "Bad digest type".
    let digest_bytes = digest_fixed(&algo_name, bytes)
        .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;

    Ok(Term::binary(digest_bytes))
}

/// Compute a fixed-length digest by OTP algorithm-atom name, shared by
/// `crypto:hash/2` and the ECDSA/RSA Plaintext-hash paths.
///
/// Returns the digest bytes for any recognised fixed-length algorithm, or
/// `None` for the XOF algorithms (`shake128`/`shake256`, which are crypto:
/// hash_xof/3 only) and for any unrecognised atom. The set mirrors OTP's
/// `hash_algorithm()` type (`lib/crypto/src/crypto.erl`) -- exactly the digests
/// `crypto:hash/2` accepts.
///
/// Callers map the `None` to the class their context demands: `crypto:hash/2`
/// raises `notsup`; the ECDSA verify/sign path raises `badarg` ("Bad digest
/// type", `lib/crypto/c_src/pkey.c:278`), matching OTP's behaviour for each.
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

// ---------------------------------------------------------------------------
// Public BIF body: crypto:hash_xof/3
// ---------------------------------------------------------------------------

/// `crypto:hash_xof(Algorithm, Binary, OutputLength) -> Binary`
///
/// XOF = extendable-output function. Supported algorithms: `shake128`, `shake256`.
///
/// OTP source: `lib/crypto/src/crypto.erl:hash_xof/3`
/// C NIF:      `lib/crypto/c_src/hash.c:hash_xof_nif`
///
/// `OutputLength` is in **bits** (not bytes), matching OTP semantics.
/// The output binary will have `OutputLength / 8` bytes (rounded down).
/// OTP verified: `crypto:hash_xof(shake128, <<"abc">>, 128)` returns 16 bytes.
///
/// A fixed-length digest atom (`sha256`, `md5`, ...) is also accepted, at
/// exactly its own digest length, because OTP accepts it: the C NIF runs
/// `EVP_DigestFinalXOF` over a non-XOF context, which succeeds when the
/// requested length equals the digest length.
///
/// # Errors
///
/// Raises `error:badarg` when:
///
/// - `Data` is not an iodata value, or `OutputLength` is not a non-negative
///   integer;
/// - `Algorithm` is not an atom, or is an atom `crypto` does not recognise
///   (OTP raises `error:{badarg, {"hash.c", 175}, "Bad digest type"}` here);
/// - `Algorithm` is a fixed-length digest and `OutputLength` is not that
///   digest's own length. Below its length OTP also fails, with
///   `error:{error, #{...}, "Low-level call EVP_DigestFinalXOF failed"}`;
///   above it, OTP returns the digest followed by uninitialised heap memory,
///   which DREAM deliberately does not reproduce. Both are recorded in
///   `docs/process/upstream-issues.md` and `docs/process/upstream-footguns.md`.
#[dreamvm_bif_macro::bif(module = "crypto", name = "hash_xof", arity = 3, cost = 10)]
pub fn bif_hash_xof_3(algo: Term, data: Term, output_length: Term) -> Result<Term, Exception> {
    let data_bytes = flatten_iodata(&data)?;
    let bytes = data_bytes.as_ref();

    // OutputLength is in BITS (OTP semantics; verified against OTP 29.0.5).
    // Convert to bytes by dividing by 8 (truncating; odd lengths produce
    // fewer bytes than requested, matching OTP's behaviour for non-multiples-of-8).
    // OTP source: lib/crypto/c_src/hash.c, hash_xof_nif -- the C NIF calls
    // EVP_DigestFinalXOF with length in bytes = Length >> 3.
    let out_len_bits = match output_length.view() {
        ReprView::Int(n) if n >= 0 => n as usize,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let out_len = out_len_bits / 8;

    let digest_bytes: Vec<u8> = match algo.view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            // SHAKE128: security 128 bits; arbitrary output length.
            // OTP: lib/crypto/c_src/hash.c, EVP_shake128 path. OTP 26+.
            "shake128" => {
                use sha3::digest::ExtendableOutput;
                use sha3::digest::Update;
                let mut hasher = Shake128::default();
                Update::update(&mut hasher, bytes);
                hasher.finalize_boxed(out_len).to_vec()
            }
            // SHAKE256: security 256 bits; arbitrary output length.
            // OTP: lib/crypto/c_src/hash.c, EVP_shake256 path. OTP 26+.
            "shake256" => {
                use sha3::digest::ExtendableOutput;
                use sha3::digest::Update;
                let mut hasher = Shake256::default();
                Update::update(&mut hasher, bytes);
                hasher.finalize_boxed(out_len).to_vec()
            }
            // A fixed-length digest atom, or an atom crypto does not know.
            //
            // OTP does NOT reject a fixed-length atom here. `hash_xof_nif`
            // resolves the digest through the same `get_digest_type` table
            // `crypto:hash/2` uses and then calls `EVP_DigestFinalXOF` on a
            // non-XOF context, which OpenSSL accepts only when the requested
            // length equals the digest length. Probed live against OTP 29.0.5:
            //   crypto:hash_xof(sha256, <<"abc">>, 256) = crypto:hash(sha256, <<"abc">>)
            //   crypto:hash_xof(md5, <<"abc">>, 128)    = crypto:hash(md5, <<"abc">>)
            // and the same holds for sha, sha512, sha3_256, ripemd160, sm3,
            // blake2b. Matching that is BEAM compatibility on an input a
            // program can really send; refusing it was a divergence.
            //
            // The other two lengths are refused, for different reasons:
            //
            // - Below the digest length OTP also fails, with
            //   `error:{error, #{...}, "Low-level call EVP_DigestFinalXOF
            //   failed"}` (`hash.c:583`). The reason embeds the C file and
            //   line, which DREAM cannot reproduce; badarg is the closest
            //   stable atom, the same choice this file makes elsewhere.
            // - Above the digest length OTP SUCCEEDS and returns the digest
            //   followed by whatever was in the freshly allocated binary:
            //   `crypto:hash_xof(sha256, <<"abc">>, 512)` differs between runs
            //   and contains stack and heap addresses. That is an upstream
            //   information leak, recorded in `docs/process/upstream-issues.md`;
            //   reproducing it would mean handing uninitialised memory to a
            //   BEAM program, so DREAM deliberately raises instead.
            //
            // An unrecognised atom is `digest_fixed`'s `None`, and OTP raises
            // `error:{badarg,{"hash.c",175},"Bad digest type"}` for it --
            // probed live. `sha1` is not an OTP algorithm atom (the canonical
            // SHA-1 atom is `sha`), and `digest_fixed` does not know it, so it
            // lands on the same badarg `crypto:hash/2` gives it.
            name => {
                let digest = digest_fixed(name, bytes)
                    .ok_or_else(|| Exception::error(Term::atom(atom_badarg().clone())))?;
                if digest.len() != out_len {
                    return Err(Exception::error(Term::atom(atom_badarg().clone())));
                }
                digest
            }
        },
        _ => {
            return Err(Exception::error(Term::atom(atom_badarg().clone())));
        }
    };

    Ok(Term::binary(digest_bytes))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn atom_term(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
    }

    fn binary_term(b: &[u8]) -> Term {
        Term::binary(b.to_vec())
    }

    fn result_bytes(result: Result<Term, Exception>) -> Vec<u8> {
        let t = result.expect("hash must succeed");
        match t.view() {
            ReprView::Binary(v) => v.to_vec(),
            other => panic!("expected Binary, got {other:?}"),
        }
    }

    /// MD4 test vectors from RFC 1320 section A.5.
    ///
    /// MD4 ("") = 31d6cfe0d16ae931b73c59d7e0c089c0
    /// MD4 ("abc") = a448017aaf21d8525fc10ae87aa6729d
    #[test]
    fn md4_empty_string_rfc1320() {
        let result = bif_hash_2_inner(atom_term("md4"), binary_term(b""));
        let bytes = result_bytes(result);
        assert_eq!(bytes.len(), 16, "MD4 output is 16 bytes");
        // RFC 1320 Section A.5: MD4("") = 31d6cfe0d16ae931b73c59d7e0c089c0
        let expected: &[u8] = &[
            0x31, 0xd6, 0xcf, 0xe0, 0xd1, 0x6a, 0xe9, 0x31, 0xb7, 0x3c, 0x59, 0xd7, 0xe0, 0xc0,
            0x89, 0xc0,
        ];
        assert_eq!(bytes, expected, "MD4(\"\") must match RFC 1320 test vector");
    }

    #[test]
    fn md4_abc_rfc1320() {
        let result = bif_hash_2_inner(atom_term("md4"), binary_term(b"abc"));
        let bytes = result_bytes(result);
        // RFC 1320 Section A.5: MD4 ("abc") = a448017aaf21d8525fc10ae87aa6729d
        let expected: &[u8] = &[
            0xa4, 0x48, 0x01, 0x7a, 0xaf, 0x21, 0xd8, 0x52, 0x5f, 0xc1, 0x0a, 0xe8, 0x7a, 0xa6,
            0x72, 0x9d,
        ];
        assert_eq!(
            bytes, expected,
            "MD4(\"abc\") must match RFC 1320 test vector"
        );
    }

    #[test]
    fn md4_output_length_is_16_bytes() {
        let result = bif_hash_2_inner(atom_term("md4"), binary_term(b"hello world"));
        let bytes = result_bytes(result);
        assert_eq!(bytes.len(), 16, "MD4 always produces 16-byte output");
    }

    #[test]
    fn md4_unknown_algo_raises_badarg() {
        // OTP 29.0.5: crypto:hash(unknown_algo, _) raises error:{badarg,...}.
        // DREAM raises the bare atom error:badarg.
        let result = bif_hash_2_inner(atom_term("no_such_hash"), binary_term(b"test"));
        assert!(result.is_err(), "unknown hash algo must raise error");
    }

    // --- flatten_iodata borrow contract ------------------------------------
    //
    // The zero-copy fast path is asserted the same way the `dreamvm-nif` B2/B3
    // gate asserts its borrowing set (tests/alloc_borrow.rs): the borrowed slice
    // must ALIAS the source term's own backing (same pointer). A copy would
    // allocate AND fail the pointer check, so pointer identity subsumes an
    // allocation count -- and the workspace forbids `unsafe`, ruling out a
    // counting global allocator anyway.

    #[test]
    fn flatten_contiguous_binary_borrows_the_backing() {
        let term = binary_term(b"a single contiguous crypto payload");
        let backing = term.as_binary().expect("binary term");

        let flat = flatten_iodata(&term).expect("binary flattens");

        assert!(
            matches!(flat, Cow::Borrowed(_)),
            "a single binary must borrow, not copy"
        );
        assert_eq!(
            flat.as_ptr(),
            backing.as_ptr(),
            "flatten must alias the term's backing (zero-copy = zero allocs)"
        );
        assert_eq!(&*flat, backing);
    }

    #[test]
    fn flatten_empty_binary_borrows() {
        let term = binary_term(b"");
        let flat = flatten_iodata(&term).expect("empty binary flattens");
        assert!(
            matches!(flat, Cow::Borrowed(_)),
            "an empty binary is still a single binary -- borrow it"
        );
        assert!(flat.is_empty());
    }

    #[test]
    fn flatten_iolist_owns_a_distinct_buffer() {
        // `[<<"ab">>, <<"cd">>]` -- genuine multi-segment iodata.
        let list = Term::cons(
            binary_term(b"ab"),
            Term::cons(binary_term(b"cd"), Term::nil()),
        );

        let flat = flatten_iodata(&list).expect("iolist flattens");

        assert!(
            matches!(flat, Cow::Owned(_)),
            "a multi-segment iolist must be flattened into an owned buffer"
        );
        assert_eq!(&*flat, b"abcd");
    }

    #[test]
    fn flatten_improper_iolist_with_binary_tail_owns() {
        // `[<<"ab">> | <<"cd">>]` -- improper list, binary tail (valid iodata).
        let list = Term::cons(binary_term(b"ab"), binary_term(b"cd"));
        let flat = flatten_iodata(&list).expect("improper iolist flattens");
        assert!(matches!(flat, Cow::Owned(_)));
        assert_eq!(&*flat, b"abcd");
    }

    #[test]
    fn flatten_non_iodata_raises_badarg() {
        // An atom is not iodata; matches `iolist_to_binary/1` rejecting it.
        assert!(flatten_iodata(&atom_term("not_iodata")).is_err());
    }
    // --- crypto:hash_xof/3 over a fixed-length digest atom -----------------
    //
    // OTP does not reject a non-XOF atom here (probed live against OTP 29.0.5),
    // so neither does DREAM, at exactly the digest's own length.

    #[test]
    fn hash_xof_accepts_a_fixed_length_digest_at_its_own_length() {
        for (algo, bits) in [
            ("sha256", 256),
            ("md5", 128),
            ("sha", 160),
            ("sha3_256", 256),
            ("ripemd160", 160),
            ("blake2b", 512),
        ] {
            let xof = result_bytes(bif_hash_xof_3_inner(
                atom_term(algo),
                binary_term(b"abc"),
                Term::int(bits),
            ));
            let plain = result_bytes(bif_hash_2_inner(atom_term(algo), binary_term(b"abc")));
            assert_eq!(
                xof, plain,
                "crypto:hash_xof({algo}, <<\"abc\">>, {bits}) must equal crypto:hash({algo}, ...)"
            );
        }
    }

    #[test]
    fn hash_xof_refuses_a_fixed_length_digest_at_any_other_length() {
        // Below the digest length OTP fails too, with a reason tuple carrying
        // the C file and line. Above it OTP returns the digest followed by
        // uninitialised heap memory; DREAM refuses rather than reproduce that.
        for bits in [8, 128, 512] {
            assert!(
                bif_hash_xof_3_inner(atom_term("sha256"), binary_term(b"abc"), Term::int(bits))
                    .is_err(),
                "sha256 XOF at {bits} bits must raise"
            );
        }
    }

    #[test]
    fn hash_xof_unknown_algorithm_atom_raises() {
        // OTP: error:{badarg,{"hash.c",175},"Bad digest type"}. `sha1` is not an
        // OTP algorithm atom either -- the canonical SHA-1 atom is `sha`.
        for algo in ["no_such_hash", "sha1"] {
            assert!(
                bif_hash_xof_3_inner(atom_term(algo), binary_term(b"abc"), Term::int(256)).is_err(),
                "{algo} must raise"
            );
        }
    }
}
