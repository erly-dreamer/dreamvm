//! Differential KAT + contract battery for `crypto:pbkdf2_hmac/5`.
//!
//! Captured against OTP 29.0.5 (the `mise.toml`-pinned reference) via
//! `escript` + `crypto:pbkdf2_hmac/5`. PBKDF2 output is byte-defined
//! (PKCS#5 v2.1 / RFC 8018) so a wrong byte is a silent compatibility break;
//! these assert exact bytes.
//!
//! ## The OTP-29 eligibility contract (root cause: `c_src/pbkdf2_hmac.c` +
//! `c_src/digest.c`)
//!
//! OTP's `pbkdf2_hmac` NIF gates the digest on the `PBKDF2_ELIGIBLE_DIGEST`
//! flag, which `digest.c` sets on EXACTLY the SHA-1 + SHA-2 family:
//! `sha, sha224, sha256, sha384, sha512, sha512_224, sha512_256`. Every other
//! digest -- `sha3_*`, `md5`, `md4`, `ripemd160`, `sm3`, `blake2b`, `blake2s`,
//! the SHAKE XOFs, AND the `sha1` alias (the C decoder only knows the atom
//! `sha`) -- raises `error:badarg` ("Not eligible digest type" / "Bad digest
//! type"). Probed live against OTP 29.0.5 this lane.
//!
//! Additionally, the Erlang wrapper (`crypto:pbkdf2_hmac/5`) passes `Pass` and
//! `Salt` STRAIGHT to the NIF with no `iolist_to_binary`, so a non-`binary()`
//! Pass/Salt (charlist or iolist) raises `error:badarg` ("Not binary"). Only an
//! actual binary is accepted (empty binary is fine). The native entry first
//! validates `Iter` and `KeyLen`, then the worker validates digest, password,
//! and salt. OTP keeps requests through `100` iterations and `64` output bytes
//! direct and schedules larger requests as dirty CPU work.
//!
//! DREAM uses the bare `badarg` / `notsup` atom rather than OTP's 3-tuple
//! `{badarg, {File, Line}, Msg}` (the documented crate-wide convention; pure
//! BEAM code does not pattern-match the location tuple). These tests assert the
//! error *class* and the exact accepted/rejected digest set, plus byte-exact
//! output for the eligible digests.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("valid atom"))
}

fn bin(b: &[u8]) -> Term {
    Term::binary(b.to_vec())
}

fn call(table: &BifTable, args: &[Term]) -> Result<Term, Exception> {
    let bif_ref = table
        .lookup("crypto", "pbkdf2_hmac", 5)
        .expect("crypto:pbkdf2_hmac/5 must be registered");
    table.dispatch(bif_ref, args).map(|br| match br {
        NativeOutcome::Return(t) => t,
        _ => unreachable!("off-slot PBKDF2 dispatch must complete synchronously"),
    })
}

fn pbkdf2(
    table: &BifTable,
    algo: &str,
    pass: &[u8],
    salt: &[u8],
    iter: i64,
    keylen: i64,
) -> Result<Vec<u8>, Exception> {
    call(
        table,
        &[
            atom(algo),
            bin(pass),
            bin(salt),
            Term::int(iter),
            Term::int(keylen),
        ],
    )
    .map(|t| match t.view() {
        ReprView::Binary(v) => v.to_vec(),
        other => panic!("expected Binary, got {other:?}"),
    })
}

// ---------------------------------------------------------------------------
// Byte-exact KATs for the eligible digests (OTP 29.0.5)
// ---------------------------------------------------------------------------

/// One PBKDF2 known-answer vector: `(algo, pass, salt, iter, keylen,
/// expected_hex)` captured from OTP 29.0.5.
type Kat = (
    &'static str,
    &'static [u8],
    &'static [u8],
    i64,
    i64,
    &'static str,
);

const KATS: &[Kat] = &[
    // RFC 6070 PBKDF2-HMAC-SHA1 vectors (independent of OTP; OTP-confirmed).
    (
        "sha",
        b"password",
        b"salt",
        1,
        20,
        "0c60c80f961f0e71f3a9b524af6012062fe037a6",
    ),
    (
        "sha",
        b"password",
        b"salt",
        2,
        20,
        "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957",
    ),
    (
        "sha",
        b"password",
        b"salt",
        4096,
        20,
        "4b007901b765489abead49d926f721d065a429c1",
    ),
    (
        "sha",
        b"passwordPASSWORDpassword",
        b"saltSALTsaltSALTsaltSALTsaltSALTsalt",
        4096,
        25,
        "3d2eec4fe41c849b80c8d83662c0e44a8b291a964cf2f07038",
    ),
    (
        "sha",
        b"pass\0word",
        b"sa\0lt",
        4096,
        16,
        "56fa6aa75548099dcc37d7f03425e0c3",
    ),
    // OTP-29.0.5-captured 4096/32 for the SHA-2 family.
    (
        "sha",
        b"password",
        b"salt",
        4096,
        32,
        "4b007901b765489abead49d926f721d065a429c12e463f6c4cd79401085b03db",
    ),
    (
        "sha224",
        b"password",
        b"salt",
        4096,
        32,
        "218c453bf90635bd0a21a75d172703ff6108ef603f65bb821aedade1d6961683",
    ),
    (
        "sha256",
        b"password",
        b"salt",
        4096,
        32,
        "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a",
    ),
    (
        "sha384",
        b"password",
        b"salt",
        4096,
        32,
        "559726be38db125bc85ed7895f6e3cf574c7a01c080c3447db1e8a76764deb3c",
    ),
    (
        "sha512",
        b"password",
        b"salt",
        4096,
        32,
        "d197b1b33db0143e018b12f3d1d1479e6cdebdcc97c5c0f87f6902e072f457b5",
    ),
    (
        "sha512_224",
        b"password",
        b"salt",
        4096,
        32,
        "ed54af699cc307e08965098bda5ff4e41ea1931f46da771c1ea9128e52f91ade",
    ),
    (
        "sha512_256",
        b"password",
        b"salt",
        4096,
        32,
        "f2fbe5f8ec3618bb145279a8c6a8dfa476c282a3ed53d8c257d51ce021d3877d",
    ),
    // RFC 7914 PBKDF2-HMAC-SHA256 scrypt-helper vector.
    (
        "sha256",
        b"passwd",
        b"salt",
        1,
        64,
        "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc49ca9cccf179b645991664b39d77ef317c71b845b1e30bd509112041d3a19783",
    ),
    // OTP-captured sha512 1/64.
    (
        "sha512",
        b"password",
        b"salt",
        1,
        64,
        "867f70cf1ade02cff3752599a3a53dc4af34c7a669815ae5d513554e1c8cf252c02d470a285a0501bad999bfe943c08f050235d7d68b1da55e63f73b60a57fce",
    ),
];

#[test]
fn pbkdf2_eligible_digests_match_otp_byte_for_byte() {
    let table = BifTable::new();
    for (algo, pass, salt, iter, keylen, expected) in KATS {
        let got = pbkdf2(&table, algo, pass, salt, *iter, *keylen)
            .unwrap_or_else(|e| panic!("{algo} {iter}/{keylen} must derive, got {e:?}"));
        assert_eq!(
            hex(&got),
            *expected,
            "pbkdf2_hmac({algo}, .., {iter}, {keylen}) byte mismatch vs OTP 29.0.5"
        );
    }
}

// ---------------------------------------------------------------------------
// Eligibility: OTP accepts only the SHA-1 + SHA-2 family; everything else
// raises error:badarg ("Not eligible digest type" / "Bad digest type").
// ---------------------------------------------------------------------------

#[test]
fn pbkdf2_ineligible_digests_raise_badarg_like_otp() {
    let table = BifTable::new();
    // Every one of these returns a derived key in OpenSSL-less impls but OTP 29
    // rejects them. A claimed-but-wrong KDF is the prime BEAM-compat defect.
    let ineligible = [
        "sha3_224",
        "sha3_256",
        "sha3_384",
        "sha3_512",
        "md5",
        "md4",
        "ripemd160",
        "sm3",
        "blake2b",
        "blake2s",
        "shake128",
        "shake256",
        // The `sha1` ALIAS: OTP's C digest decoder only knows the atom `sha`.
        "sha1",
        // Pure garbage.
        "bogus_algo",
    ];
    for algo in ineligible {
        let err = pbkdf2(&table, algo, b"password", b"salt", 1, 20).expect_err(&format!(
            "pbkdf2_hmac({algo}, ..) must raise badarg like OTP 29.0.5"
        ));
        assert_eq!(
            err.class,
            dreamvm_error::Class::Error,
            "pbkdf2_hmac({algo}, ..) must be error class"
        );
        // The reason atom is `badarg` (not `notsup`): OTP raises badarg for an
        // ineligible/unknown digest in pbkdf2 specifically.
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "pbkdf2_hmac({algo}, ..) reason must be badarg, got {:?}",
            err.value
        );
    }
}

// ---------------------------------------------------------------------------
// Pass / Salt must be actual binaries (no iolist flattening, like OTP's NIF).
// ---------------------------------------------------------------------------

#[test]
fn pbkdf2_non_binary_pass_or_salt_raises_badarg() {
    let table = BifTable::new();
    let valid_atom = atom("sha256");
    // Pass as an improper iolist term (a list) -- OTP raises "Not binary".
    let list_pass = Term::cons(Term::int(b'p' as i64), Term::nil());
    let err = call(
        &table,
        &[
            valid_atom.clone(),
            list_pass,
            bin(b"salt"),
            Term::int(1),
            Term::int(8),
        ],
    )
    .expect_err("charlist Pass must raise badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);

    // Salt as a list -- OTP raises "Not binary".
    let list_salt = Term::cons(Term::int(b's' as i64), Term::nil());
    let err = call(
        &table,
        &[
            valid_atom,
            bin(b"pw"),
            list_salt,
            Term::int(1),
            Term::int(8),
        ],
    )
    .expect_err("charlist Salt must raise badarg");
    assert_eq!(err.class, dreamvm_error::Class::Error);
}

#[test]
fn pbkdf2_empty_binary_pass_and_salt_ok() {
    let table = BifTable::new();
    // OTP accepts empty binaries for Pass and Salt.
    assert!(pbkdf2(&table, "sha256", b"", b"salt", 1, 8).is_ok());
    assert!(pbkdf2(&table, "sha256", b"pw", b"", 1, 8).is_ok());
}

// ---------------------------------------------------------------------------
// Iter / KeyLen guards (OTP: both must be > 0 integers).
// ---------------------------------------------------------------------------

#[test]
fn pbkdf2_bad_iter_and_keylen_raise_badarg() {
    let table = BifTable::new();
    assert!(
        pbkdf2(&table, "sha256", b"p", b"s", 0, 8).is_err(),
        "iter=0"
    );
    assert!(
        pbkdf2(&table, "sha256", b"p", b"s", -1, 8).is_err(),
        "iter=-1"
    );
    assert!(
        pbkdf2(&table, "sha256", b"p", b"s", 1, 0).is_err(),
        "keylen=0"
    );
    assert!(
        pbkdf2(&table, "sha256", b"p", b"s", 1, -1).is_err(),
        "keylen=-1"
    );
}

/// OTP accepts an unsigned 64-bit iteration term at the NIF boundary, but its
/// OpenSSL backend cannot execute `2^32` rounds and raises its ordinary
/// low-level `error` result. DREAM preserves that distinction instead of
/// narrowing the input to a misleading `badarg`.
#[test]
fn pbkdf2_iteration_above_backend_range_raises_error_like_otp() {
    let table = BifTable::new();
    let huge = Term::bigint(num_bigint::BigInt::from(1_u64 << 32));
    let err = call(
        &table,
        &[atom("sha256"), bin(b"p"), bin(b"s"), huge, Term::int(1)],
    )
    .expect_err("the backend cannot represent 2^32 iterations");
    assert_eq!(err.class, dreamvm_error::Class::Error);
    assert!(
        matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
        "OTP's low-level failure maps to DREAM's bare error reason, got {:?}",
        err.value
    );
}

/// The pinned OTP/OpenSSL implementation validates a `uint64`, then narrows it
/// to C `int`. On Linux `2^32 + 1` therefore executes one round. This is an
/// awkward edge, but it is observable BEAM behavior and avoids silently
/// changing the accepted integer domain.
#[test]
fn pbkdf2_uint64_iteration_preserves_otp_backend_narrowing() {
    let table = BifTable::new();
    let wrapped = Term::bigint(num_bigint::BigInt::from((1_u64 << 32) + 1));
    let got = call(
        &table,
        &[atom("sha"), bin(b"p"), bin(b"s"), wrapped, Term::int(1)],
    )
    .expect("OTP narrows 2^32+1 to one iteration");
    assert!(
        matches!(got.view(), ReprView::Binary(bytes) if bytes == [0x84]),
        "OTP 29.0.5 returns <<132>>, got {got:?}"
    );
}
