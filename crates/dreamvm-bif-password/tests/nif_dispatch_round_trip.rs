//! End-to-end cross-VM round-trip tests through the password-NIF BIF surface.
//!
//! These drive the BIFs through `BifTable::dispatch` -- the exact path the
//! interpreter's `try_intercept_password_nif` takes -- rather than calling the
//! primitive functions directly. They assert the hard cross-VM credential
//! round-trip invariant from the design (`docs/crates/dreamvm-bif-password.md`,
//! "Output-format fidelity contract"):
//!
//!   1. A hash a *reference C-BEAM / community NIF* produced verifies under
//!      DREAM's native kernel.
//!   2. A hash DREAM's native kernel produces is in the standard format and
//!      verifies under DREAM (and, by format identity, under C BEAM).
//!
//! The reference hashes below are standard `$2b$` / PHC strings produced by
//! independent implementations of the SAME algorithm `:bcrypt_elixir` /
//! `:argon2_elixir` run (OpenBSD bcrypt, the P-H-C argon2 reference). The
//! community NIFs emit byte-for-byte these formats, so verifying them proves
//! the swap is credential-compatible.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_password::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

/// Dispatch an MFA through the password BifTable, returning the result term.
fn call(table: &BifTable, module: &str, function: &str, args: Vec<Term>) -> Term {
    let arity = args.len() as u32;
    let bif_ref = table
        .lookup(module, function, arity)
        .unwrap_or_else(|| panic!("no BIF for {module}:{function}/{arity}"));
    match table.dispatch(bif_ref, &args) {
        Ok(NativeOutcome::Return(t)) => t,
        Ok(_) => panic!("password BIF unexpectedly trapped / returned a fun-call"),
        Err(exc) => panic!("password BIF raised: {exc:?}"),
    }
}

fn charlist(bytes: &[u8]) -> Term {
    bytes
        .iter()
        .rev()
        .fold(Term::nil(), |acc, &b| Term::cons(Term::int(b as i64), acc))
}

fn charlist_bytes(t: &Term) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(h, tl) => {
                match h.view() {
                    ReprView::Int(n) => out.push(n as u8),
                    _ => panic!("non-byte in charlist"),
                }
                let next = tl.clone();
                cur = next;
            }
            _ => panic!("improper charlist"),
        }
    }
}

fn as_int(t: &Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        _ => panic!("expected int, got {t:?}"),
    }
}

fn as_binary(t: &Term) -> Vec<u8> {
    match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => panic!("expected binary, got {t:?}"),
    }
}

// ===========================================================================
// bcrypt -- Elixir.Bcrypt.Base
// ===========================================================================

#[test]
fn bcrypt_reference_2b_hash_verifies_through_checkpass_nif() {
    // A standard $2b$ hash produced by the OpenBSD/Python bcrypt reference --
    // the exact format :bcrypt_elixir's bcrypt_nif emits. Password:
    // "correctbatteryhorsestapler". checkpass_nif returns 0 on match.
    let table = BifTable::new();
    let known = b"$2b$04$EGdrhbKUv8Oc9vGiXX0HQOxSg445d458Muh7DAHskb6QbtCvdxcie";
    let r = call(
        &table,
        "Elixir.Bcrypt.Base",
        "checkpass_nif",
        vec![charlist(b"correctbatteryhorsestapler"), charlist(known)],
    );
    assert_eq!(as_int(&r), 0, "reference $2b$ hash must verify (return 0)");

    let bad = call(
        &table,
        "Elixir.Bcrypt.Base",
        "checkpass_nif",
        vec![charlist(b"wrong"), charlist(known)],
    );
    assert_eq!(as_int(&bad), -1, "wrong password must not verify");
}

#[test]
fn bcrypt_dream_produced_hash_round_trips_through_the_full_nif_surface() {
    let table = BifTable::new();
    // gensalt_nif(CSalt[16], LogRounds, Minor='b') -> 29-byte salt binary.
    let salt = call(
        &table,
        "Elixir.Bcrypt.Base",
        "gensalt_nif",
        vec![
            Term::binary(vec![0x11u8; 16]),
            Term::int(4),
            Term::int(b'b' as i64),
        ],
    );
    let salt_bytes = as_binary(&salt);
    assert_eq!(salt_bytes.len(), 29);
    assert!(salt_bytes.starts_with(b"$2b$04$"));

    // hash_nif(Password::charlist, Salt::charlist) -> 60-byte hash binary.
    let hash = call(
        &table,
        "Elixir.Bcrypt.Base",
        "hash_nif",
        vec![charlist(b"hunter2"), charlist(&salt_bytes)],
    );
    let hash_bytes = as_binary(&hash);
    assert_eq!(hash_bytes.len(), 60, "bcrypt hash is 60 bytes");
    assert!(hash_bytes.starts_with(b"$2b$04$"));

    // checkpass_nif round-trips the DREAM-produced hash.
    let r = call(
        &table,
        "Elixir.Bcrypt.Base",
        "checkpass_nif",
        vec![charlist(b"hunter2"), charlist(&hash_bytes)],
    );
    assert_eq!(as_int(&r), 0);

    // Independent cross-check: the standard `bcrypt` crate (a DIFFERENT entry
    // point than the NIF surface) verifies the same hash -- proving the output
    // is a real, portable $2b$ string, not a DREAM-local artefact.
    let hash_str = std::str::from_utf8(&hash_bytes).unwrap();
    assert!(
        bcrypt::verify("hunter2", hash_str).unwrap(),
        "DREAM-produced bcrypt hash must verify under the reference bcrypt crate"
    );
}

// ===========================================================================
// argon2 -- Elixir.Argon2.Base
// ===========================================================================

#[test]
fn argon2_reference_phc_hash_verifies_through_verify_nif() {
    // PHC string from the P-H-C phc-winner-argon2 reference (m=32,t=3,p=4,
    // password="password", salt="somesalt") -- the format :argon2_elixir's
    // argon2_nif emits. verify_nif returns 0 on match, -35 on mismatch.
    let table = BifTable::new();
    let phc =
        b"$argon2id$v=19$m=32,t=3,p=4$c29tZXNhbHQ$uwzICj5nEUlSaRVBjG7v52G7GdXS1WegF3A+DOpqsFw";
    // Type 2 = Argon2id (the variant in the ident; the kernel honours the
    // parsed ident, so the arg is advisory -- matches the C NIF).
    let r = call(
        &table,
        "Elixir.Argon2.Base",
        "verify_nif",
        vec![
            charlist(phc),
            Term::binary(b"password".to_vec()),
            Term::int(2),
        ],
    );
    assert_eq!(as_int(&r), 0, "reference argon2id PHC hash must verify (0)");

    let bad = call(
        &table,
        "Elixir.Argon2.Base",
        "verify_nif",
        vec![charlist(phc), Term::binary(b"wrong".to_vec()), Term::int(2)],
    );
    assert_eq!(as_int(&bad), -35, "wrong password must mismatch (-35)");
}

#[test]
fn argon2_dream_produced_hash_round_trips_through_hash_then_verify_nif() {
    let table = BifTable::new();
    // hash_nif(t=1, M=8 [256 KiB], p=1, pwd, salt, raw=0, hashlen=32,
    //          encodedlen=96, type=2, version=0) -> {HashHex, Encoded}.
    let result = call(
        &table,
        "Elixir.Argon2.Base",
        "hash_nif",
        vec![
            Term::int(1),
            Term::int(8),
            Term::int(1),
            Term::binary(b"password".to_vec()),
            Term::binary(b"0123456789abcdef".to_vec()),
            Term::int(0),
            Term::int(32),
            Term::int(96),
            Term::int(2),
            Term::int(0),
        ],
    );
    let elems = match result.view() {
        ReprView::Tuple(t) => t.to_vec(),
        _ => panic!("hash_nif must return a 2-tuple"),
    };
    let encoded = charlist_bytes(&elems[1]);
    let encoded_str = std::str::from_utf8(&encoded).unwrap();
    assert!(
        encoded_str.starts_with("$argon2id$v=19$m=256,t=1,p=1$"),
        "expected PHC string with the requested params, got {encoded_str}"
    );

    // verify_nif round-trips the DREAM-produced encoded hash.
    let ok = call(
        &table,
        "Elixir.Argon2.Base",
        "verify_nif",
        vec![
            charlist(&encoded),
            Term::binary(b"password".to_vec()),
            Term::int(2),
        ],
    );
    assert_eq!(as_int(&ok), 0);

    // Independent cross-check: the RustCrypto argon2 verifier (a DIFFERENT
    // entry point) verifies the same PHC string -- proving portability.
    use argon2::Argon2;
    use argon2::password_hash::{PasswordHash, PasswordVerifier};
    let parsed = PasswordHash::new(encoded_str).unwrap();
    assert!(
        Argon2::default()
            .verify_password(b"password", &parsed)
            .is_ok(),
        "DREAM-produced argon2id PHC must verify under the reference verifier"
    );
}
