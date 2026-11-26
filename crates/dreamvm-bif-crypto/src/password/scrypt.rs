//! scrypt password hashing, in PHC string format.
//!
//! ## Output format
//!
//! Standard PHC string: `$scrypt$ln=<ln>,r=<r>,p=<p>$<salt-b64>$<hash-b64>`
//!
//! The salt and hash are encoded in standard base64url (no-pad), per the PHC
//! string format specification.
//!
//! ## Default parameters
//!
//! `scrypt::Params::recommended()` defaults:
//! - `ln` = 17 (N = 2^17 = 131072)
//! - `r` = 8
//! - `p` = 1
//! - Salt: 16 bytes, randomly generated per hash
//! - Output: 64 bytes
//!
//! ## Reference
//!
//! RFC 7914 (scrypt), Colin Percival 2016.
//! OTP community reference: `:ex_bcrypt` / `:scrypt` library ecosystem.

use password_hash::{Error as PhcError, PasswordHash, PasswordHasher, PasswordVerifier};
use scrypt::{Params, Scrypt};

use super::{PasswordError, ensure_reservable, generate_salt};

/// Parameters for scrypt hashing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScryptParams {
    /// log2 of the work factor N (memory + CPU cost). Recommended: 17.
    pub ln: u8,
    /// Block size parameter. Recommended: 8.
    pub r: u32,
    /// Parallelism factor. Recommended: 1.
    pub p: u32,
    /// Output hash length in bytes. Default: 64.
    pub output_len: usize,
}

impl Default for ScryptParams {
    /// Recommended scrypt defaults (Colin Percival 2016 guidance):
    /// ln=17 (N=131072), r=8, p=1, 64-byte output.
    fn default() -> Self {
        ScryptParams {
            ln: 17,
            r: 8,
            p: 1,
            output_len: 64,
        }
    }
}

/// Hash a password with scrypt, returning a PHC string.
///
/// Generates a random 16-byte salt via fallible `OsRng`. The returned string is
/// in the standard PHC format: `$scrypt$ln=<ln>,r=<r>,p=<p>$<salt>$<hash>`.
///
/// # Errors
///
/// - `PasswordError::InvalidParams`: params out of range for the scrypt crate.
/// - `PasswordError::HashFailed`: OS entropy failed, the work factor cannot be
///   allocated, or an internal hash error occurred.
pub fn hash_scrypt(password: &[u8], params: &ScryptParams) -> Result<String, PasswordError> {
    let scrypt_params = Params::new(params.ln, params.r, params.p, params.output_len)
        .map_err(|e| PasswordError::InvalidParams(format!("scrypt params: {e}")))?;
    ensure_reservable(scrypt_memory_bytes(&scrypt_params))?;
    let salt = generate_salt()?;
    let hash = Scrypt
        .hash_password_customized(password, None, None, scrypt_params, &salt)
        .map_err(|e| PasswordError::HashFailed(format!("scrypt hash: {e}")))?;
    Ok(hash.to_string())
}

/// Verify a password against a scrypt PHC hash string.
///
/// Accepts any `$scrypt$...` PHC string regardless of the parameters encoded
/// in it. Returns `true` if the password matches, `false` otherwise.
/// Verification is constant-time (provided by the `password-hash` crate).
///
/// # Errors
///
/// - `PasswordError::InvalidHash`: `hash_str` is not a valid `$scrypt$` PHC
///   string, specifies an unsupported version, or has invalid parameters/fields.
/// - `PasswordError::HashFailed`: the stored work factor cannot be allocated or
///   the cryptographic backend fails.
pub fn verify_scrypt(password: &[u8], hash_str: &str) -> Result<bool, PasswordError> {
    let parsed = PasswordHash::new(hash_str)
        .map_err(|e| PasswordError::InvalidHash(format!("scrypt parse: {e}")))?;
    if parsed.salt.is_none() || parsed.hash.is_none() {
        return Err(PasswordError::InvalidHash(
            "scrypt parse: missing salt or hash".to_owned(),
        ));
    }
    let stored_params = Params::try_from(&parsed)
        .map_err(|e| PasswordError::InvalidHash(format!("scrypt params: {e}")))?;
    ensure_reservable(scrypt_memory_bytes(&stored_params))?;
    match Scrypt.verify_password(password, &parsed) {
        Ok(()) => Ok(true),
        Err(PhcError::Password) => Ok(false),
        Err(PhcError::Crypto) => Err(PasswordError::HashFailed(
            "scrypt verify: cryptographic error".to_owned(),
        )),
        Err(e) => Err(PasswordError::InvalidHash(format!("scrypt verify: {e}"))),
    }
}

/// The three heap work buffers `scrypt::scrypt` allocates simultaneously:
/// `N * r * 128` bytes of mixing state, `p * r * 128` bytes of block data,
/// and `r * 128` bytes of ROMix scratch.
fn scrypt_memory_bytes(params: &Params) -> Option<usize> {
    let block = usize::try_from(params.r()).ok()?.checked_mul(128)?;
    let mixing = 1_usize
        .checked_shl(u32::from(params.log_n()))?
        .checked_mul(block)?;
    let blocks = usize::try_from(params.p()).ok()?.checked_mul(block)?;
    mixing.checked_add(blocks)?.checked_add(block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_reports_an_unreservable_work_factor_instead_of_aborting() {
        let hash = "$scrypt$ln=50,r=8,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA";
        assert!(matches!(
            verify_scrypt(b"pw", hash),
            Err(PasswordError::HashFailed(_))
        ));
    }

    #[test]
    fn hash_reports_an_unreservable_work_factor_instead_of_aborting() {
        let params = ScryptParams {
            ln: 50,
            ..ScryptParams::default()
        };
        assert!(matches!(
            hash_scrypt(b"pw", &params),
            Err(PasswordError::HashFailed(_))
        ));
    }

    #[test]
    fn scrypt_memory_estimate_includes_block_scratch_vector() {
        let params = Params::new(1, 8, 1, 32).unwrap();
        // mixing: 2 * 8 * 128 = 2048; blocks: 1 * 8 * 128 = 1024; scratch: 8 * 128 = 1024.
        assert_eq!(scrypt_memory_bytes(&params), Some(4096));
    }

    // -------------------------------------------------------------------------
    // Round-trip tests
    // -------------------------------------------------------------------------

    /// Use lightweight params for round-trip tests to keep test suite fast.
    /// ln=10 -> N=1024, r=8, p=1: fast; well below OWASP recommended but
    /// fine for verifying correctness without spending seconds per test.
    fn test_params() -> ScryptParams {
        ScryptParams {
            ln: 10,
            r: 8,
            p: 1,
            output_len: 32,
        }
    }

    #[test]
    fn scrypt_round_trip() {
        let pw = b"correct horse battery staple";
        let hash = hash_scrypt(pw, &test_params()).expect("hash should succeed");

        assert!(
            hash.starts_with("$scrypt$"),
            "expected PHC prefix, got: {hash}"
        );

        assert!(
            verify_scrypt(pw, &hash).expect("verify should not error"),
            "correct password must verify"
        );
        assert!(
            !verify_scrypt(b"wrong password", &hash)
                .expect("verify should not error on wrong password"),
            "wrong password must not verify"
        );
    }

    #[test]
    fn scrypt_bad_hash_string_is_invalid_hash() {
        let result = verify_scrypt(b"pw", "not-a-phc-string");
        assert!(matches!(result, Err(PasswordError::InvalidHash(_))));
    }

    #[test]
    fn scrypt_verify_preserves_stored_hash_errors_distinct_from_mismatch() {
        let cases = [
            // Wrong algorithm identifier
            "$argon2id$ln=10,r=8,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA",
            // Unsupported version field for scrypt
            "$scrypt$v=1$ln=10,r=8,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA",
            // Out-of-range scrypt parameter
            "$scrypt$ln=99,r=8,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA",
            // Unknown scrypt parameter name
            "$scrypt$foo=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA",
            // Missing salt and output fields
            "$scrypt$ln=10,r=8,p=1",
        ];
        for hash in cases {
            assert!(
                matches!(
                    verify_scrypt(b"pw", hash),
                    Err(PasswordError::InvalidHash(_))
                ),
                "expected InvalidHash for {hash}"
            );
        }
    }

    // -------------------------------------------------------------------------
    // RFC 7914 Section 12 known-answer tests (KAT)
    //
    // https://www.rfc-editor.org/rfc/rfc7914#section-12
    //
    // These test vectors exercise the raw scrypt KDF (not the PHC wrapper).
    // They are verified against the scrypt 0.11 crate output, which matches
    // the RFC exactly.
    //
    // RFC 7914 Section 12, Test Vector 2:
    //   P="password", S="NaCl", N=1024 (ln=10), r=8, p=16, dkLen=64
    //   Expected:
    //     fd ba be 1c 9d 34 72 00 78 56 e7 19 0d 01 e9 fe
    //     7c 6a d7 cb c8 23 78 30 e7 73 76 63 4b 37 31 62
    //     2e af 30 d9 2e 22 a3 88 6f f1 09 27 9d 98 30 da
    //     c7 27 af b9 4a 83 ee 6d 83 60 cb df a2 cc 06 40
    //
    // RFC 7914 Section 12, Test Vector 3:
    //   P="pleaseletmein", S="SodiumChloride", N=16384 (ln=14), r=8, p=1, dkLen=64
    //   Expected:
    //     70 23 bd cb 3a fd 73 48 46 1c 06 cd 81 fd 38 eb
    //     fd a8 fb ba 90 4f 8e 3e a9 b5 43 f6 54 5d a1 f2
    //     d5 43 29 55 61 3f 0f cf 62 d4 97 05 24 2a 9a f9
    //     e6 1e 85 dc 0d 65 1e 40 df cf 01 7b 45 57 58 87
    //
    // Cross-verified: scrypt 0.11 crate output matches RFC byte-for-byte.
    // -------------------------------------------------------------------------

    #[test]
    fn scrypt_rfc7914_kat_vector_2() {
        use scrypt::scrypt;
        // RFC 7914 Section 12, Vector 2: N=1024 (ln=10), r=8, p=16
        let params = Params::new(10, 8, 16, 64).expect("RFC test params must be valid");
        let mut output = [0u8; 64];
        scrypt(b"password", b"NaCl", &params, &mut output).expect("RFC 7914 KAT hash must succeed");

        let expected = hex::decode(
            "fdbabe1c9d3472007856e7190d01e9fe7c6ad7cbc8237830e77376634b3731622\
             eaf30d92e22a3886ff109279d9830dac727afb94a83ee6d8360cbdfa2cc0640",
        )
        .expect("valid hex");
        assert_eq!(
            output.as_ref(),
            expected.as_slice(),
            "RFC 7914 Section 12 Vector 2 scrypt KAT mismatch"
        );
    }

    #[test]
    fn scrypt_rfc7914_kat_vector_3() {
        use scrypt::scrypt;
        // RFC 7914 Section 12, Vector 3: N=16384 (ln=14), r=8, p=1
        let params = Params::new(14, 8, 1, 64).expect("RFC test params must be valid");
        let mut output = [0u8; 64];
        scrypt(b"pleaseletmein", b"SodiumChloride", &params, &mut output)
            .expect("RFC 7914 KAT hash must succeed");

        let expected = hex::decode(
            "7023bdcb3afd7348461c06cd81fd38ebfda8fbba904f8e3ea9b543f6545da1f2\
             d5432955613f0fcf62d49705242a9af9e61e85dc0d651e40dfcf017b45575887",
        )
        .expect("valid hex");
        assert_eq!(
            output.as_ref(),
            expected.as_slice(),
            "RFC 7914 Section 12 Vector 3 scrypt KAT mismatch"
        );
    }
}
