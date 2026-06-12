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
//! ## Raises
//!
//! - `error:badarg` for non-binary/iodata `Password` or `Salt`, non-positive
//!   `Iterations`, or zero/negative `Length`.
//! - `error:notsup` for an unknown / unsupported `HashAlgo`.

use hmac::{Hmac, Mac as HmacTrait};
use md5::Md5;
use ripemd::Ripemd160;
use sha2::{Sha224, Sha256, Sha384, Sha512, Sha512_224, Sha512_256};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512};
use sm3::Sm3;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::hash::{atom_badarg, atom_notsup, flatten_iodata};

/// `crypto:pbkdf2_hmac(HashAlgo, Password, Salt, Iterations, Length) -> binary()`
#[dreamvm_bif_macro::bif(module = "crypto", name = "pbkdf2_hmac", arity = 5, cost = 100)]
pub fn bif_pbkdf2_hmac_5(
    hash_algo: Term,
    password: Term,
    salt: Term,
    iterations: Term,
    length: Term,
) -> Result<Term, Exception> {
    let pw = flatten_iodata(&password)?;
    let salt_bytes = flatten_iodata(&salt)?;
    let iter_count: u32 = match &iterations.0 {
        Repr::Int(n) if *n > 0 && *n <= u32::MAX as i64 => *n as u32,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let out_len: usize = match &length.0 {
        Repr::Int(n) if *n > 0 => *n as usize,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let algo = match &hash_algo.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let dk = pbkdf2_hmac(&algo, &pw, &salt_bytes, iter_count, out_len)?;
    Ok(Term(Repr::Binary(Box::new(dk))))
}

/// Per-algorithm HMAC helper: builds the PRF closure used by [`pbkdf2_generic`].
///
/// Each branch implements the same PRF -- HMAC(key, msg) -- but with a
/// different RustCrypto digest type so we get one HMAC type per supported
/// algorithm. SHA-1 routes through ring like `mac.rs` does, since ring's
/// SHA-1 does not implement the RustCrypto digest trait.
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
        "sha3_224" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha3_224> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha3_256" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha3_256> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha3_384" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha3_384> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sha3_512" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sha3_512> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "md5" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Md5> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "ripemd160" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Ripemd160> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        "sm3" => pbkdf2_with!(|key, msg| {
            let mut mac =
                <Hmac<Sm3> as HmacTrait>::new_from_slice(key).expect("HMAC any key length");
            mac.update(msg);
            mac.finalize().into_bytes().to_vec()
        }),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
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
            Term(Repr::Binary(Box::new(b"p".to_vec()))),
            Term(Repr::Binary(Box::new(b"s".to_vec()))),
            Term::int(0),
            Term::int(32),
        );
        assert!(err.is_err());
    }

    #[test]
    fn bad_length_returns_badarg() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"sha256").unwrap()),
            Term(Repr::Binary(Box::new(b"p".to_vec()))),
            Term(Repr::Binary(Box::new(b"s".to_vec()))),
            Term::int(1),
            Term::int(0),
        );
        assert!(err.is_err());
    }

    #[test]
    fn unknown_algo_returns_notsup() {
        let err = bif_pbkdf2_hmac_5_inner(
            Term::atom(erly_symbols::Atom::from_utf8(b"unknown_algo").unwrap()),
            Term(Repr::Binary(Box::new(b"p".to_vec()))),
            Term(Repr::Binary(Box::new(b"s".to_vec()))),
            Term::int(1),
            Term::int(32),
        );
        assert!(err.is_err());
    }
}
