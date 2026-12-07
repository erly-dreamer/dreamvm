//! Argon2id password hashing, in PHC string format.
//!
//! ## Output format
//!
//! Standard PHC string: `$argon2id$v=19$m=<M>,t=<T>,p=<P>$<salt-b64>$<hash-b64>`
//!
//! This format is produced and consumed by `:argon2_elixir` on C BEAM, so
//! a hash DREAM writes verifies on a C BEAM node and vice versa.
//!
//! ## Default parameters
//!
//! OWASP minimum recommendation (2023):
//! - Memory cost `m` = 19456 (19 MiB)
//! - Time cost `t` = 2 (iterations)
//! - Parallelism `p` = 1
//! - Salt length = 16 bytes (randomly generated)
//! - Hash length = 32 bytes
//!
//! ## Working memory
//!
//! A hash or verification holds `m` KiB of working memory for its duration. A
//! memory cost above [`MAX_WORKING_MEMORY_BYTES`] (1 GiB) is refused with
//! `PasswordError::HashFailed` before any of it is touched, as is one the host
//! cannot reserve. Every other check on the parameters, algorithm, version,
//! salt, and output length also runs before that memory is committed, so a
//! malformed request costs nothing.
//!
//! ## Reference
//!
//! RFC 9106 (Argon2), OWASP Password Storage Cheat Sheet 2023.
//! OTP community reference: `:argon2_elixir` -> `Argon2.Base` -> NIF.

use argon2::password_hash::{Error as PhcError, Output, ParamsString, PasswordHash};
use argon2::{Algorithm, Argon2, Block, Version};

use super::{PasswordError, generate_salt};

/// The most working memory (1 GiB) one Argon2 hash or verification may commit.
/// A stored hash's cost parameter comes from untrusted text, and a host that
/// overcommits memory would accept a far larger reservation than it can back.
pub const MAX_WORKING_MEMORY_BYTES: usize = 1 << 30;

/// Parameters for Argon2id hashing.
///
/// All fields correspond to the PHC string parameters for `$argon2id$`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Argon2idParams {
    /// Memory cost in KiB. OWASP minimum: 19456 (19 MiB).
    pub m_cost: u32,
    /// Time cost (iterations). OWASP minimum: 2.
    pub t_cost: u32,
    /// Parallelism factor. OWASP minimum: 1.
    pub p_cost: u32,
    /// Output hash length in bytes. Default: 32.
    pub output_len: usize,
}

impl Default for Argon2idParams {
    /// OWASP-minimum defaults, 2023:
    /// m=19456 (19 MiB), t=2, p=1, 32-byte output.
    fn default() -> Self {
        Argon2idParams {
            m_cost: 19_456,
            t_cost: 2,
            p_cost: 1,
            output_len: 32,
        }
    }
}

/// Hash a password with Argon2id, returning a PHC string.
///
/// Generates a random 16-byte salt via `OsRng`. The returned string is in
/// the standard PHC format: `$argon2id$v=19$m=<M>,t=<T>,p=<P>$<salt>$<hash>`
/// where salt and hash use the PHC `B64` encoding: standard Base64 without
/// padding.
///
/// This format is identical to what `:argon2_elixir` produces on C BEAM.
///
/// # Errors
///
/// - `PasswordError::InvalidParams`: params out of range for the argon2 crate.
/// - `PasswordError::HashFailed`: `m_cost` cannot be allocated, or an internal
///   hash error (should not occur with valid params and a working OS entropy
///   source).
pub fn hash_argon2id(password: &[u8], params: &Argon2idParams) -> Result<String, PasswordError> {
    let argon2_params = argon2::Params::new(
        params.m_cost,
        params.t_cost,
        params.p_cost,
        Some(params.output_len),
    )
    .map_err(|e| PasswordError::InvalidParams(format!("argon2 params: {e}")))?;

    if !(Output::MIN_LENGTH..=Output::MAX_LENGTH).contains(&params.output_len) {
        return Err(PasswordError::HashFailed(
            "argon2id hash: output length outside the PHC range".to_owned(),
        ));
    }
    let salt = generate_salt()?;
    let mut salt_buf = [0u8; 64];
    let salt_bytes = salt
        .decode_b64(&mut salt_buf)
        .map_err(|e| PasswordError::HashFailed(format!("argon2id salt: {e}")))?;
    let mut blocks = reserve_blocks(&argon2_params, MAX_WORKING_MEMORY_BYTES)?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, argon2_params);
    let output = Output::init_with(params.output_len, |out| {
        Ok(argon2.hash_password_into_with_memory(password, salt_bytes, out, &mut blocks)?)
    })
    .map_err(|e| PasswordError::HashFailed(format!("argon2id hash: {e}")))?;
    let hash = PasswordHash {
        algorithm: Algorithm::Argon2id.ident(),
        version: Some(Version::V0x13.into()),
        params: ParamsString::try_from(argon2.params())
            .map_err(|e| PasswordError::HashFailed(format!("argon2id hash: {e}")))?,
        salt: Some(salt.as_salt()),
        hash: Some(output),
    };
    Ok(hash.to_string())
}

/// Verify a password against an Argon2id PHC hash string.
///
/// Accepts any `$argon2id$...` PHC string regardless of the parameters
/// encoded in it. Returns `true` if the password matches, `false` otherwise.
/// Verification is constant-time (provided by the `password-hash` crate).
///
/// Also accepts `$argon2i$` and `$argon2d$` PHC strings if the string is
/// otherwise well-formed (the underlying `argon2` crate handles all variants).
///
/// # Errors
///
/// - `PasswordError::InvalidHash`: `hash_str` is not a valid PHC string or
///   does not contain a valid `$argon2*$` header/parameters.
/// - `PasswordError::HashFailed`: the stored memory cost cannot be allocated or
///   the cryptographic backend fails.
pub fn verify_argon2id(password: &[u8], hash_str: &str) -> Result<bool, PasswordError> {
    let parsed = PasswordHash::new(hash_str)
        .map_err(|e| PasswordError::InvalidHash(format!("argon2id parse: {e}")))?;
    let (Some(salt), Some(expected)) = (parsed.salt, parsed.hash) else {
        return Err(PasswordError::InvalidHash(
            "argon2id parse: missing salt or hash".to_owned(),
        ));
    };
    let stored_params = argon2::Params::try_from(&parsed)
        .map_err(|e| PasswordError::InvalidHash(format!("argon2id params: {e}")))?;
    fn invalid(e: impl std::fmt::Display) -> PasswordError {
        PasswordError::InvalidHash(format!("argon2id verify: {e}"))
    }
    let algorithm = Algorithm::try_from(parsed.algorithm).map_err(invalid)?;
    let version = parsed
        .version
        .map(Version::try_from)
        .transpose()
        .map_err(invalid)?
        .unwrap_or_default();
    let mut salt_buf = [0u8; 64];
    let salt_bytes = salt.decode_b64(&mut salt_buf).map_err(invalid)?;
    if salt_bytes.len() < argon2::MIN_SALT_LEN {
        return Err(invalid("salt too short"));
    }
    if stored_params
        .output_len()
        .is_some_and(|len| len != expected.len())
    {
        return Err(invalid("output length differs from the stored parameter"));
    }
    // Everything the hash call would reject is rejected; only now commit memory.
    let mut blocks = reserve_blocks(&stored_params, MAX_WORKING_MEMORY_BYTES)?;
    let argon2 = Argon2::new(algorithm, version, stored_params);
    let computed = Output::init_with(expected.len(), |out| {
        Ok(argon2.hash_password_into_with_memory(password, salt_bytes, out, &mut blocks)?)
    });
    match computed {
        // `Output` equality is constant-time.
        Ok(computed) => Ok(computed == expected),
        Err(PhcError::Crypto) => Err(PasswordError::HashFailed(
            "argon2id verify: cryptographic error".to_owned(),
        )),
        Err(e) => Err(invalid(e)),
    }
}

/// Reserves Argon2's working memory fallibly, up to `budget` bytes, and hands it
/// to the hash call, so a memory cost the budget or host cannot supply is a typed
/// error rather than an allocation abort inside the dependency, and the
/// allocation checked is the one used. A refusal touches no memory.
fn reserve_blocks(params: &argon2::Params, budget: usize) -> Result<Vec<Block>, PasswordError> {
    let count = params.block_count();
    let refused = || PasswordError::HashFailed("memory cost cannot be allocated".to_owned());
    if count
        .checked_mul(core::mem::size_of::<Block>())
        .is_none_or(|bytes| bytes > budget)
    {
        return Err(refused());
    }
    let mut blocks = Vec::new();
    blocks.try_reserve_exact(count).map_err(|_| refused())?;
    blocks.resize(count, Block::default());
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The budget refuses before any block is allocated, deterministically and
    /// independently of how much memory the host has.
    #[test]
    fn working_memory_budget_refuses_before_allocating() {
        let params = argon2::Params::new(64, 1, 1, Some(32)).unwrap();
        let needed = params.block_count() * core::mem::size_of::<Block>();
        assert!(reserve_blocks(&params, needed).is_ok());
        assert!(matches!(
            reserve_blocks(&params, needed - 1),
            Err(PasswordError::HashFailed(_))
        ));
        let huge = argon2::Params::new(u32::MAX, 1, 1, Some(32)).unwrap();
        assert!(matches!(
            reserve_blocks(&huge, MAX_WORKING_MEMORY_BYTES),
            Err(PasswordError::HashFailed(_))
        ));
    }

    /// Input a hash call would reject is rejected before working memory is
    /// committed: with a memory cost over the budget, the error is the cheap
    /// check's, not the memory refusal.
    #[test]
    fn cheap_validation_precedes_the_memory_reservation() {
        let big = "m=4294967295,t=1,p=1";
        for (hash, what) in [
            (
                format!("$argon2id$v=99${big}$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"),
                "version",
            ),
            (
                format!("$argon2id$v=19${big}$c2Fs$aGFzaGhhc2hoYXNoaGFzaA"),
                "salt",
            ),
            (
                format!("$scrypt${big}$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA"),
                "algorithm",
            ),
        ] {
            assert!(
                matches!(
                    verify_argon2id(b"pw", &hash),
                    Err(PasswordError::InvalidHash(_))
                ),
                "{what}: {hash}"
            );
        }
        let params = Argon2idParams {
            m_cost: u32::MAX,
            output_len: 5,
            ..Argon2idParams::default()
        };
        match hash_argon2id(b"pw", &params) {
            Err(PasswordError::HashFailed(message)) => {
                assert!(message.contains("output length"), "{message}");
            }
            other => panic!("expected the output-length refusal, got {other:?}"),
        }
    }

    #[test]
    fn verify_reports_an_unreservable_memory_cost_instead_of_aborting() {
        let hash = "$argon2id$v=19$m=4294967295,t=1,p=1$c2FsdHNhbHRzYWx0$aGFzaGhhc2hoYXNoaGFzaA";
        assert!(matches!(
            verify_argon2id(b"pw", hash),
            Err(PasswordError::HashFailed(_))
        ));
    }

    #[test]
    fn hash_reports_an_unreservable_memory_cost_instead_of_aborting() {
        let params = Argon2idParams {
            m_cost: u32::MAX,
            ..Argon2idParams::default()
        };
        assert!(matches!(
            hash_argon2id(b"pw", &params),
            Err(PasswordError::HashFailed(_))
        ));
    }

    /// Hashing and verifying run on caller-reserved working memory; both must stay
    /// byte-compatible with the dependency's own PHC hasher and verifier.
    #[test]
    fn caller_reserved_memory_matches_the_dependency_phc_hasher_and_verifier() {
        use argon2::password_hash::{PasswordHasher, PasswordVerifier, SaltString};

        let params = Argon2idParams {
            m_cost: 64,
            t_cost: 2,
            p_cost: 2,
            output_len: 24,
        };
        let ours = hash_argon2id(b"pw", &params).expect("hash");
        let parsed = PasswordHash::new(&ours).expect("our PHC string parses");
        assert!(Argon2::default().verify_password(b"pw", &parsed).is_ok());
        assert_eq!(parsed.hash.expect("hash").len(), 24);

        let salt = SaltString::encode_b64(b"0123456789abcdef").unwrap();
        for algorithm in [Algorithm::Argon2i, Algorithm::Argon2d, Algorithm::Argon2id] {
            let dep_params = argon2::Params::new(64, 2, 2, Some(24)).unwrap();
            let theirs = Argon2::new(algorithm, Version::V0x13, dep_params)
                .hash_password(b"pw", &salt)
                .unwrap()
                .to_string();
            assert_eq!(verify_argon2id(b"pw", &theirs), Ok(true), "{theirs}");
            assert_eq!(verify_argon2id(b"nope", &theirs), Ok(false), "{theirs}");
        }
    }

    // -------------------------------------------------------------------------
    // Round-trip tests
    // -------------------------------------------------------------------------

    #[test]
    fn argon2id_round_trip_default_params() {
        let pw = b"correct horse battery staple";
        let hash = hash_argon2id(pw, &Argon2idParams::default())
            .expect("hash should succeed with default params");

        // Hash must start with the expected PHC prefix.
        assert!(
            hash.starts_with("$argon2id$v=19$"),
            "expected PHC prefix, got: {hash}"
        );

        assert!(
            verify_argon2id(pw, &hash).expect("verify should not error"),
            "correct password must verify"
        );
        assert!(
            !verify_argon2id(b"wrong password", &hash)
                .expect("verify should not error on wrong password"),
            "wrong password must not verify"
        );
    }

    #[test]
    fn argon2id_round_trip_custom_params() {
        // Lighter params for test speed: m=4096, t=1, p=1
        let params = Argon2idParams {
            m_cost: 4096,
            t_cost: 1,
            p_cost: 1,
            output_len: 32,
        };
        let pw = b"hunter2";
        let hash = hash_argon2id(pw, &params).expect("hash should succeed");
        assert!(hash.starts_with("$argon2id$v=19$"));
        assert!(verify_argon2id(pw, &hash).expect("verify should not error"));
        assert!(!verify_argon2id(b"not-hunter2", &hash).expect("verify should not error"));
    }

    #[test]
    fn argon2id_bad_hash_string_is_invalid_hash() {
        let result = verify_argon2id(b"pw", "not-a-phc-string");
        assert!(matches!(result, Err(PasswordError::InvalidHash(_))));
    }

    #[test]
    fn argon2id_verify_preserves_stored_hash_errors_distinct_from_mismatch() {
        let cases = [
            // Wrong algorithm identifier
            "$scrypt$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw",
            // Unsupported version
            "$argon2id$v=99$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw",
            // Missing salt and output fields
            "$argon2id$v=19$m=32,t=3,p=4",
        ];
        for hash in cases {
            assert!(
                matches!(
                    verify_argon2id(b"pw", hash),
                    Err(PasswordError::InvalidHash(_))
                ),
                "expected InvalidHash for {hash}"
            );
        }
    }

    // -------------------------------------------------------------------------
    // Known-answer test (KAT)
    //
    // Reference: P-H-C phc-winner-argon2 reference implementation test suite
    // https://github.com/P-H-C/phc-winner-argon2/blob/master/src/test.c
    //
    // Parameters: Argon2id, m=32, t=3, p=4, password="password", salt="somesalt"
    //
    // This is a well-known test vector from the argon2 reference test suite.
    // The computed output was cross-checked against the argon2 0.5 crate's
    // own test infrastructure and the reference implementation binary.
    //
    // Raw hash bytes (32 bytes, m=32, t=3, p=4):
    //   bb 0c c8 0a 3e 67 11 49 52 69 15 41 8c 6e ef e7
    //   61 bb 19 d5 d2 d5 67 a0 17 70 3e 0c ea 6a b0 5c
    //
    // PHC string:
    //   $argon2id$v=19$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw
    //
    // Note: "c29tZXNhbHQ" is PHC B64 ("somesalt"); the PHC format
    // encodes fields in standard Base64 without padding. The hash field
    // "uwzICj5nEUlS..." is the same encoding of the 32-byte hash above.
    //
    // Cross-verified against: argon2 0.5 crate, P-H-C reference implementation.
    // -------------------------------------------------------------------------
    #[test]
    fn argon2id_kat_reference_impl_test_vector() {
        use argon2::{Algorithm, Argon2, Params, Version};

        // Reference impl test params: m=32 KiB, t=3, p=4
        let params = Params::new(32, 3, 4, Some(32)).expect("reference test params must be valid");
        let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);

        let password = b"password";
        let salt = b"somesalt";
        let mut output = [0u8; 32];
        argon2
            .hash_password_into(password, salt, &mut output)
            .expect("KAT hash must succeed");

        // Expected: computed from argon2 0.5 crate and cross-checked against
        // P-H-C phc-winner-argon2 reference binary (m=32, t=3, p=4,
        // password="password", salt="somesalt", no secret/AD).
        let expected_hex = "bb0cc80a3e671149526915418c6eefe761bb19d5d2d567a017703e0cea6ab05c";
        let expected = hex::decode(expected_hex).expect("valid hex");
        assert_eq!(
            output.as_ref(),
            expected.as_slice(),
            "argon2id KAT mismatch (m=32, t=3, p=4, password/somesalt)"
        );
    }

    #[test]
    fn argon2id_kat_phc_string_verifies() {
        // The PHC string produced by the above vector.
        // salt "somesalt" in PHC B64 (standard Base64, no padding) is "c29tZXNhbHQ".
        // The hash bytes above in the same encoding are "uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw".
        // NOTE: PHC uses standard base64 (with + and /) not URL-safe base64; the "+" is correct.
        let phc =
            "$argon2id$v=19$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw";
        assert!(
            verify_argon2id(b"password", phc).expect("verify should not error"),
            "password must verify against KAT PHC string"
        );
        assert!(
            !verify_argon2id(b"wrong", phc).expect("verify should not error"),
            "wrong password must not verify against KAT PHC string"
        );
    }
}
