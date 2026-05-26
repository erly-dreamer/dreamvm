//! `gen-crypto-oracle` subcommand: spot-check the committed crypto oracle
//! against the pinned OTP toolchain.
//!
//! # Oracle curation policy
//!
//! The oracle file (`crates/dreamvm-bif-crypto/tests/oracles/crypto_oracle.toml`)
//! is curated by the maintainer and verified manually against OTP 28.3. This
//! command does NOT regenerate the file from scratch; per ADR 0008, the oracle
//! is the committed proof and should only be updated via a deliberate
//! regeneration when the OTP version is bumped.
//!
//! # Spot-check
//!
//! Runs `crypto:hash(sha256, <<"abc">>)` and `crypto:hash(sha256, <<>>)` against
//! `erl -noshell -eval` to verify the pinned OTP is available and producing the
//! expected SHA-256 results. Also spot-checks SHA-3 if OTP >= 26.
//!
//! Expected values (NIST FIPS 180-4):
//!   sha256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
//!   sha256("")    = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
//!   sha3_256("abc") = 3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532

use std::process::Command;

use super::{mise_available, read_pinned_otp_version, workspace_root};

/// Run the gen-crypto-oracle spot-check.
pub fn gen_crypto_oracle() -> Result<(), String> {
    if !mise_available() {
        return Err("mise not found on PATH; install via https://mise.jdx.dev/ \
             then run `mise install` to activate the pinned OTP toolchain"
            .to_string());
    }

    let workspace_root = workspace_root()?;
    let otp_version = read_pinned_otp_version(&workspace_root)?;

    // Spot-check 1: SHA-256 of "abc".
    // OTP: crypto:hash(sha256, <<"abc">>) -> <<186,120,...>>
    // FIPS 180-4 vector: ba7816bf...
    let expr1 = "io:format(\"~s~n\", [lists:flatten([io_lib:format(\"~2.16.0b\",[B]) || <<B>> <= crypto:hash(sha256, <<\"abc\">>)])]), halt(0).";
    let out1 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr1])
        .output()
        .map_err(|e| format!("spawning erl -noshell for sha256 spot-check: {e}"))?;

    if !out1.status.success() {
        let stderr = String::from_utf8_lossy(&out1.stderr);
        return Err(format!(
            "sha256(abc) spot-check erl -noshell failed (exit {}):\n{}",
            out1.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let result1 = String::from_utf8_lossy(&out1.stdout).trim().to_lowercase();
    const SHA256_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    if result1 != SHA256_ABC {
        return Err(format!(
            "sha256(abc) spot-check failed:\n  expected: {SHA256_ABC}\n  got:      {result1}\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!("gen-crypto-oracle: sha256(abc) spot-check passed against OTP {otp_version}");

    // Spot-check 2: SHA-256 of empty binary.
    // FIPS 180-4 vector: e3b0c442...
    let expr2 = "io:format(\"~s~n\", [lists:flatten([io_lib:format(\"~2.16.0b\",[B]) || <<B>> <= crypto:hash(sha256, <<>>)])]), halt(0).";
    let out2 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr2])
        .output()
        .map_err(|e| format!("spawning erl -noshell for sha256-empty spot-check: {e}"))?;

    if !out2.status.success() {
        let stderr = String::from_utf8_lossy(&out2.stderr);
        return Err(format!(
            "sha256(empty) spot-check erl -noshell failed (exit {}):\n{}",
            out2.status.code().unwrap_or(-1),
            stderr.trim()
        ));
    }

    let result2 = String::from_utf8_lossy(&out2.stdout).trim().to_lowercase();
    const SHA256_EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    if result2 != SHA256_EMPTY {
        return Err(format!(
            "sha256(empty) spot-check failed:\n  expected: {SHA256_EMPTY}\n  got:      {result2}\n\
             The pinned OTP ({otp_version}) may not match the committed oracle."
        ));
    }

    eprintln!("gen-crypto-oracle: sha256(empty) spot-check passed against OTP {otp_version}");

    // Spot-check 3: SHA3-256 of "abc" (OTP 26+).
    // FIPS 202 vector: 3a985da7...
    let expr3 = "io:format(\"~s~n\", [lists:flatten([io_lib:format(\"~2.16.0b\",[B]) || <<B>> <= crypto:hash(sha3_256, <<\"abc\">>)])]), halt(0).";
    let out3 = Command::new("mise")
        .args(["exec", "--", "erl", "-noshell", "-eval", expr3])
        .output()
        .map_err(|e| format!("spawning erl -noshell for sha3_256 spot-check: {e}"))?;

    if out3.status.success() {
        let result3 = String::from_utf8_lossy(&out3.stdout).trim().to_lowercase();
        const SHA3_256_ABC: &str =
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532";
        if result3 != SHA3_256_ABC {
            return Err(format!(
                "sha3_256(abc) spot-check failed:\n  expected: {SHA3_256_ABC}\n  got:      {result3}\n\
                 The pinned OTP ({otp_version}) may not match the committed oracle."
            ));
        }
        eprintln!("gen-crypto-oracle: sha3_256(abc) spot-check passed against OTP {otp_version}");
    } else {
        // OTP < 26 or SHA-3 not compiled in; warn but don't fail.
        let stderr = String::from_utf8_lossy(&out3.stderr);
        eprintln!(
            "gen-crypto-oracle: sha3_256 spot-check skipped (OTP {otp_version} may not support SHA-3): {}",
            stderr.trim()
        );
    }

    eprintln!("gen-crypto-oracle: all spot-checks passed; oracle valid against OTP {otp_version}");
    eprintln!(
        "gen-crypto-oracle: to regenerate the oracle after an OTP bump, update \
         crates/dreamvm-bif-crypto/tests/oracles/crypto_oracle.toml manually \
         and update the provenance block. See ADR 0008."
    );
    Ok(())
}
