//! bcrypt password hashing, in `$2b$` format.
//!
//! ## Output format
//!
//! Standard bcrypt string: `$2b$<cost>$<22-char-salt><31-char-hash>`
//!
//! The `$2b$` variant is OpenBSD-canonical (fixed a signed/unsigned char bug
//! in the earlier `$2a$` variant). `:bcrypt_elixir` (the `phx.gen.auth`
//! default) always produces `$2b$` hashes. DREAM's output is identical in
//! format, satisfying the cross-VM credential round-trip requirement.
//!
//! ## Default cost
//!
//! Cost 12 (4096 iterations). This is `:bcrypt_elixir`'s default
//! (`Bcrypt.hash_pwd_salt/1` uses `log_rounds: 12`). The cost may be
//! overridden; valid range is 4..=31.
//!
//! ## Reference
//!
//! "A Future-Adaptable Password Scheme", Provos & Mazieres 1999.
//! OTP community reference: `:bcrypt_elixir` -> `Bcrypt.Base` -> `bcrypt_nif`.

use super::PasswordError;

/// Default bcrypt cost. Matches `:bcrypt_elixir`'s default.
pub const BCRYPT_DEFAULT_COST: u32 = 12;

/// Hash a password with bcrypt, returning a `$2b$` string.
///
/// Uses the provided `cost` (log2 of the iteration count). Typical values:
/// - 4: minimum valid cost (fast; only for testing)
/// - 10: fast development / CI
/// - 12: default (`:bcrypt_elixir` default, `phx.gen.auth`)
/// - 14: higher security / slower
///
/// A fresh random salt is generated for each call via the OS entropy source.
///
/// # Errors
///
/// - `PasswordError::HashFailed`: bcrypt crate error (e.g. invalid cost).
///   Note: bcrypt silently truncates passwords longer than 72 bytes
///   (documented bcrypt behaviour, not an error).
pub fn hash_bcrypt(password: &[u8], cost: u32) -> Result<String, PasswordError> {
    let hash = bcrypt::hash(password, cost)
        .map_err(|e| PasswordError::HashFailed(format!("bcrypt hash: {e}")))?;
    Ok(hash)
}

fn format_verify_error(err: &bcrypt::BcryptError) -> &'static str {
    match err {
        bcrypt::BcryptError::InvalidHash(_) => "bcrypt verify: invalid hash format",
        bcrypt::BcryptError::InvalidPrefix(_) => "bcrypt verify: invalid hash prefix",
        bcrypt::BcryptError::InvalidCost(_) => "bcrypt verify: invalid cost field",
        bcrypt::BcryptError::CostNotAllowed(_) => "bcrypt verify: cost out of allowed range",
        bcrypt::BcryptError::InvalidSaltLen(_) => "bcrypt verify: invalid salt length",
        bcrypt::BcryptError::InvalidBase64(_) => "bcrypt verify: invalid base64 encoding",
        bcrypt::BcryptError::Io(_) => "bcrypt verify: I/O error",
        bcrypt::BcryptError::Rand(_) => "bcrypt verify: randomness error",
        bcrypt::BcryptError::Truncation(_) => "bcrypt verify: password length error",
    }
}

/// Verify a password against a bcrypt hash string.
///
/// Accepts both `$2b$` and `$2a$` hash strings (both are valid bcrypt
/// variants; `$2a$` is the older prefix from pre-2011 implementations;
/// `$2y$` is an alias used by PHP's `password_hash`).
///
/// Returns `true` if the password matches, `false` otherwise.
/// Verification uses constant-time comparison (via `subtle::ConstantTimeEq`
/// inside the `bcrypt` crate).
///
/// # Errors
///
/// - `PasswordError::InvalidHash`: `hash_str` is not a valid bcrypt string.
pub fn verify_bcrypt(password: &[u8], hash_str: &str) -> Result<bool, PasswordError> {
    match bcrypt::verify(password, hash_str) {
        Ok(ok) => Ok(ok),
        Err(e) => Err(PasswordError::InvalidHash(
            format_verify_error(&e).to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------------------
    // Round-trip tests
    // -------------------------------------------------------------------------

    #[test]
    fn bcrypt_round_trip_default_cost() {
        let pw = b"correct horse battery staple";
        let hash = hash_bcrypt(pw, BCRYPT_DEFAULT_COST).expect("hash should succeed");

        // Output must be a valid $2b$ string.
        assert!(
            hash.starts_with("$2b$"),
            "expected $2b$ prefix, got: {hash}"
        );
        // The cost field should be 12 (default).
        assert!(
            hash.starts_with("$2b$12$"),
            "expected cost=12 in hash string, got: {hash}"
        );

        assert!(
            verify_bcrypt(pw, &hash).expect("verify should not error"),
            "correct password must verify"
        );
        assert!(
            !verify_bcrypt(b"wrong", &hash).expect("verify should not error on wrong password"),
            "wrong password must not verify"
        );
    }

    #[test]
    fn bcrypt_round_trip_low_cost() {
        // Low cost 4 for test speed (minimum valid cost).
        let pw = b"hunter2";
        let hash = hash_bcrypt(pw, 4).expect("hash should succeed");
        assert!(hash.starts_with("$2b$04$"));
        assert!(verify_bcrypt(pw, &hash).expect("verify should not error"));
        assert!(!verify_bcrypt(b"not-hunter2", &hash).expect("verify should not error"));
    }

    #[test]
    fn bcrypt_bad_hash_string_is_invalid_hash() {
        let result = verify_bcrypt(b"pw", "not-a-bcrypt-string");
        assert!(matches!(result, Err(PasswordError::InvalidHash(_))));
    }

    // -------------------------------------------------------------------------
    // Known-answer tests (KAT)
    //
    // These test vectors are from the `bcrypt` crate's own test suite
    // (crates.io/crates/bcrypt 0.16) and were produced by or verified against
    // multiple independent implementations:
    //
    // - OpenBSD bcrypt reference implementation
    // - Python `bcrypt` library
    // - Node.js `bcrypt` / `bcryptjs`
    // - Go `golang.org/x/crypto/bcrypt`
    //
    // All vectors use cost 4 (the minimum valid cost; fast for CI tests).
    //
    // Sources: bcrypt-0.16.0/src/lib.rs test module; Python bcrypt 4.x;
    // Node.js bcrypt 5.x; Go golang.org/x/crypto/bcrypt tests.
    // -------------------------------------------------------------------------

    #[test]
    fn bcrypt_kat_password_cost4() {
        // From bcrypt-0.16 crate test "can_verify_hash_generated_from_some_online_tool".
        // Password: "password", cost: 4, prefix: $2a$
        // (The bcrypt crate's verify accepts $2a$, $2b$, and $2y$ prefixes.)
        let known_hash = "$2a$04$UuTkLRZZ6QofpDOlMz32MuuxEHA43WOemOYHPz6.SjsVsyO1tDU96";
        assert!(
            verify_bcrypt(b"password", known_hash).expect("verify should not error"),
            "password 'password' should verify against $2a$04$ known hash"
        );
        assert!(
            !verify_bcrypt(b"wrong", known_hash).expect("verify should not error"),
            "wrong password must not verify"
        );
    }

    #[test]
    fn bcrypt_kat_correctbatteryhorsestapler_cost4_2b() {
        // From bcrypt-0.16 crate test "can_verify_hash_generated_from_python".
        // Password: "correctbatteryhorsestapler", cost: 4, prefix: $2b$
        let known_hash = "$2b$04$EGdrhbKUv8Oc9vGiXX0HQOxSg445d458Muh7DAHskb6QbtCvdxcie";
        assert!(
            verify_bcrypt(b"correctbatteryhorsestapler", known_hash)
                .expect("verify should not error"),
            "password should verify against $2b$04$ known hash"
        );
        assert!(
            !verify_bcrypt(b"wrong", known_hash).expect("verify should not error"),
            "wrong password must not verify against $2b$04$ hash"
        );
    }

    #[test]
    fn bcrypt_kat_correctbatteryhorsestapler_cost4_2a() {
        // From bcrypt-0.16 crate test "can_verify_hash_generated_from_node".
        // Password: "correctbatteryhorsestapler", cost: 4, prefix: $2a$
        // Verifies that DREAM accepts the $2a$ legacy prefix.
        let known_hash = "$2a$04$n4Uy0eSnMfvnESYL.bLwuuj0U/ETSsoTpRT9GVk5bektyVVa5xnIi";
        assert!(
            verify_bcrypt(b"correctbatteryhorsestapler", known_hash)
                .expect("verify should not error"),
            "password should verify against $2a$04$ known hash"
        );
    }

    #[test]
    fn bcrypt_output_uses_2b_prefix() {
        // DREAM always produces $2b$ (not $2a$ or $2y$), matching :bcrypt_elixir.
        let hash = hash_bcrypt(b"test", 4).expect("hash should succeed");
        assert!(
            hash.starts_with("$2b$"),
            "DREAM bcrypt output must use $2b$ prefix, got: {hash}"
        );
    }

    #[test]
    fn bcrypt_verify_errors_never_echo_supplied_hash_material() {
        let cases = [
            "secret-sentinel-invalid-hash-payload",
            "$9z$12$secret-sentinel-prefix-material",
            "$2b$secret-cost-sentinel$AAAAAAAAAAAAAAAAAAAAAABBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
            "$2b$12$***secret-base64-sentinel***",
        ];
        for supplied in cases {
            let err = verify_bcrypt(b"pw", supplied).expect_err("malformed hash must error");
            let display = format!("{err}");
            let debug = format!("{err:?}");
            assert!(
                !display.contains("secret-") && !debug.contains("secret-"),
                "error leaked supplied hash material: display={display:?} debug={debug:?}"
            );
        }
    }
}
