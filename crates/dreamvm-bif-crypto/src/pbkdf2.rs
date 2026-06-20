//! `crypto:pbkdf2_hmac/5` -- PBKDF2 password-based key derivation with HMAC.
//!
//! ## OTP semantics
//!
//! ```erlang
//! crypto:pbkdf2_hmac(HashAlgo, Password, Salt, Iterations, Length) -> binary()
//! ```
//!
//! Derives a `Length`-byte key from `Password` using `Salt`, running
//! `Iterations` rounds of HMAC-`HashAlgo` per output block (PKCS#5 v2.1 /
//! RFC 8018 §5.2).
//!
//! Phoenix.Token uses `Plug.Crypto.KeyGenerator.generate/6` -> this BIF to
//! derive the per-endpoint signing key from the configured secret key base.
//! Without it the LiveView static-render path crashes when it tries to
//! sign the mount token.
//!
//! OTP source: `lib/crypto/src/crypto.erl:pbkdf2_hmac/5`. C NIF:
//! `lib/crypto/c_src/pbkdf2.c`, backed by OpenSSL's
//! `PKCS5_PBKDF2_HMAC`. Bytes are algorithm-defined (RFC 8018) and
//! identical between OpenSSL and RustCrypto for the supported digests.
//!
//! ## Algorithm summary
//!
//! DK = T_1 || T_2 || ... || T_l where each block T_i = F(P, S, c, i):
//!
//! - F(P, S, c, i) = U_1 XOR U_2 XOR ... XOR U_c
//! - U_1 = HMAC(P, S || INT(i))    -- INT is 32-bit big-endian
//! - U_j = HMAC(P, U_{j-1})        -- j = 2..c
//!
//! Truncated to `Length` bytes.
//!
//! ## Digest eligibility (OTP-29 contract, root-caused against
//! `c_src/pbkdf2_hmac.c` + `c_src/digest.c`)
//!
//! OTP's `pbkdf2_hmac` NIF gates the digest on the `PBKDF2_ELIGIBLE_DIGEST`
//! flag (`digest.h:42`), which `digest.c` sets on EXACTLY the SHA-1 + SHA-2
//! family: `sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256`.
//! Every other digest -- `sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`,
//! `blake2b`, `blake2s`, the SHAKE XOFs -- raises `error:badarg` ("Not
//! eligible digest type", `pbkdf2_hmac.c:40`). Note the `sha1` *alias* is also
//! rejected: OTP's C digest decoder (`get_digest_type`) only registers the
//! atom `sha`, so `sha1` raises `error:badarg` "Bad digest type"
//! (`pbkdf2_hmac.c:36`). DREAM honoured a broader set (and the `sha1` alias),
//! producing a derived key where OTP raised badarg -- a claimed-but-wrong KDF,
//! the prime BEAM-compat defect. Now restricted to OTP's eligible set, probed
//! live against OTP 29.0.1.
//!
//! ## Pass / Salt are binaries, not iodata
//!
//! Unlike `crypto:mac/4` (whose Erlang wrapper `iolist_to_binary`s the key),
//! the `crypto:pbkdf2_hmac/5` Erlang wrapper passes `Pass` and `Salt` straight
//! to the NIF (`crypto.erl:1021`), which `enif_inspect_binary`s them. So a
//! non-`binary()` Pass/Salt (charlist / iolist) raises `error:badarg` ("Not
//! binary", `pbkdf2_hmac.c:43,46`). An empty binary is accepted.
//!
//! ## Raises
//!
//! - `error:badarg` for a non-eligible / unknown `HashAlgo` (incl. `sha1`),
//!   a non-`binary()` `Password` or `Salt`, non-positive `Iterations`, or
//!   zero/negative `Length`. (OTP uses `error:badarg` throughout -- there is
//!   no `notsup` path in `pbkdf2_hmac`.)

use hmac::{Hmac, Mac as HmacTrait};
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::hash::atom_badarg;

/// `crypto:pbkdf2_hmac(HashAlgo, Password, Salt, Iterations, Length) -> binary()`
#[dreamvm_bif_macro::bif(module = "crypto", name = "pbkdf2_hmac", arity = 5, cost = 100)]
pub fn bif_pbkdf2_hmac_5(
    hash_algo: Term,
    password: Term,
    salt: Term,
    iterations: Term,
    length: Term,
) -> Result<Term, Exception> {
    // OTP validates the digest FIRST (ahead of Pass/Salt), then requires
    // actual binaries for Pass and Salt. Mirror that order so the error a
    // caller sees matches OTP for a multiply-bad call.
    let algo = match hash_algo.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    if !is_eligible_digest(&algo) {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    let pw = binary_bytes(&password)?;
    let salt_bytes = binary_bytes(&salt)?;
    let iter_count: u32 = match iterations.view() {
        ReprView::Int(n) if n > 0 && n <= u32::MAX as i64 => n as u32,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let out_len: usize = match length.view() {
        ReprView::Int(n) if n > 0 => n as usize,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let dk = pbkdf2_hmac(&algo, &pw, &salt_bytes, iter_count, out_len)?;
    Ok(Term::binary(dk))
}

/// OTP-29's `PBKDF2_ELIGIBLE_DIGEST` set: the SHA-1 + SHA-2 family only.
///
/// The canonical SHA-1 atom is `sha`; the `sha1` alias is NOT accepted by
/// `pbkdf2_hmac` (OTP's C digest decoder only registers `sha`). Every other
/// digest raises `error:badarg` "Not eligible digest type".
/// Source: `lib/crypto/c_src/digest.c` (the `PBKDF2_ELIGIBLE_DIGEST` rows).
fn is_eligible_digest(algo: &str) -> bool {
    matches!(
        algo,
        "sha" | "sha224" | "sha256" | "sha384" | "sha512" | "sha512_224" | "sha512_256"
    )
}

/// Extract the bytes of an actual `binary()` term, raising `badarg` otherwise.
///
/// OTP's `pbkdf2_hmac` wrapper does NOT `iolist_to_binary` Pass/Salt, so a
/// charlist or iolist raises `error:badarg` "Not binary". An empty binary is
/// accepted.
fn binary_bytes(term: &Term) -> Result<Vec<u8>, Exception> {
    match term.view() {
        ReprView::Binary(v) => Ok(v.to_vec()),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// Per-algorithm HMAC helper: builds the PRF closure used by [`pbkdf2_generic`].
///
/// Only the SHA-1 + SHA-2 family is wired -- the exact set OTP's
/// `pbkdf2_hmac` NIF accepts ([`is_eligible_digest`]). SHA-1 routes through
/// ring like `mac.rs` does, since ring's SHA-1 does not implement the
/// RustCrypto digest trait. The `sha1` alias is accepted *here* because the
/// internal PBES2 caller (`pki.rs`) uses it as the RFC-8018 default PRF; the
/// public `crypto:pbkdf2_hmac/5` BIF body rejects `sha1` before reaching this
/// helper, matching OTP (see [`is_eligible_digest`]).
pub(crate) fn pbkdf2_hmac(
    algo: &str,
    pw: &[u8],
    salt: &[u8],
    iter: u32,
    out_len: usize,
) -> Result<Vec<u8>, Exception> {
    macro_rules! pbkdf2_with {
        ($prf:expr) => {
            Ok(pbkdf2_generic(out_len, $prf, pw, salt, iter))
        };
    }
    match algo {
        "sha" | "sha1" => pbkdf2_with!(|key, msg| {
            let k = ring::hmac::Key::new(ring::hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, key);
            ring::hmac::sign(&k, msg).as_ref().to_vec()
        }),
        "sha224" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha224> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha256" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha256> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha384" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha384> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha512" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha512> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha512_224" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha512_224> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha512_256" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha512_256> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// PBKDF2 main loop, parameterised over the PRF.
fn pbkdf2_generic<F>(out_len: usize, prf: F, password: &[u8], salt: &[u8], iter: u32) -> Vec<u8>
where
    F: Fn(&[u8], &[u8]) -> Vec<u8>,
{
    let mut output = Vec::with_capacity(out_len);
    let mut block_index: u32 = 1;
    while output.len() < out_len {
        // U_1 = HMAC(P, S || INT(i))
        let mut msg = Vec::with_capacity(salt.len() + 4);
        msg.extend_from_slice(salt);
        msg.extend_from_slice(&block_index.to_be_bytes());
        let u1 = prf(password, &msg);

        // F = U_1 XOR U_2 XOR ... XOR U_c
        let mut t = u1.clone();
        let mut u_prev = u1;
        for _ in 1..iter {
            let u_next = prf(password, &u_prev);
            for (a, b) in t.iter_mut().zip(u_next.iter()) {
                *a ^= *b;
            }
            u_prev = u_next;
        }
        output.extend_from_slice(&t);
        block_index += 1;
    }
    output.truncate(out_len);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 6070 test vector 1 for PBKDF2-HMAC-SHA1.
    #[test]
    fn rfc6070_sha1_vector1() {
        let dk = pbkdf2_hmac("sha", b"password", b"salt", 1, 20).unwrap();
        let expected = [
            0x0c, 0x60, 0xc8, 0x0f, 0x96, 0x1f, 0x0e, 0x71, 0xf3, 0xa9, 0xb5, 0x24, 0xaf, 0x60,
            0x12, 0x06, 0x2f, 0xe0, 0x37, 0xa6,
        ];
        assert_eq!(dk, expected);
    }

    /// RFC 6070 test vector 2 for PBKDF2-HMAC-SHA1.
    #[test]
    fn rfc6070_sha1_vector2() {
        let dk = pbkdf2_hmac("sha", b"password", b"salt", 2, 20).unwrap();
        let expected = [
            0xea, 0x6c, 0x01, 0x4d, 0xc7, 0x2d, 0x6f, 0x8c, 0xcd, 0x1e, 0xd9, 0x2a, 0xce, 0x1d,
            0x41, 0xf0, 0xd8, 0xde, 0x89, 0x57,
        ];
        assert_eq!(dk, expected);
    }

    /// RFC 7914 PBKDF2-HMAC-SHA256 test vector.
    #[test]
    fn pbkdf2_hmac_sha256_smoke() {
        let dk = pbkdf2_hmac("sha256", b"passwd", b"salt", 1, 64).unwrap();
        // Known good output from openssl PKCS5_PBKDF2_HMAC.
        // Generated locally; spot-checked against `python -m hashlib`.
        let expected_hex = "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783";
        let actual_hex: String = dk.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(actual_hex, expected_hex);
    }

    #[test]
    fn bad_iterations_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(0),
            Term::int(32),
        );
        assert!(err.is_err());
    }

    #[test]
    fn bad_length_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(1),
            Term::int(0),
        );
        assert!(err.is_err());
    }

    /// OTP-29 rejects an unknown digest with `error:badarg` (NOT `notsup`):
    /// pbkdf2 has no `notsup` path. `pbkdf2_hmac.c:36` "Bad digest type".
    #[test]
    fn unknown_algo_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"unknown_algo").unwrap()),
            Term::binary(b"p".to_vec()),
            Term::binary(b"s".to_vec()),
            Term::int(1),
            Term::int(32),
        )
        .expect_err("unknown digest must raise");
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "reason must be badarg, got {:?}",
            err.value
        );
    }

    /// A real-but-ineligible digest (sha3 / md5 / blake2 / sm3) raises badarg,
    /// matching OTP 29's `PBKDF2_ELIGIBLE_DIGEST` gate. An earlier DREAM
    /// version derived a key here -- a claimed-but-wrong KDF.
    #[test]
    fn ineligible_real_digest_returns_badarg() {
        for algo in ["sha3_256", "md5", "blake2b", "sm3", "ripemd160", "sha1"] {
            let err = bif_pbkdf2_hmac_5_inner(
                Term::atom(erly_symbols::Atom::from_utf8(algo.as_bytes()).unwrap()),
                Term::binary(b"password".to_vec()),
                Term::binary(b"salt".to_vec()),
                Term::int(1),
                Term::int(20),
            )
            .expect_err(&format!("{algo} must raise badarg (ineligible digest)"));
            assert!(
                matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
                "{algo} reason must be badarg, got {:?}",
                err.value
            );
        }
    }
}
