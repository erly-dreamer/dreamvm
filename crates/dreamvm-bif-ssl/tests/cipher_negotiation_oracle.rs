//! Differential oracle for the `ssl:*` negotiated-parameter introspection
//! surface: the suite-name codecs, the cipher-suite list reorder ops, and the
//! version / group / curve capability lists.
//!
//! # Observable under test
//!
//! These are the deterministic, handshake-free BIFs that report or transform
//! TLS negotiation parameters:
//!   - `ssl:suite_to_str/1` / `suite_to_openssl_str/1` / `str_to_suite/1`
//!   - `ssl:prepend_cipher_suites/2` / `append_cipher_suites/2`
//!   - `ssl:versions/0`
//!   - `ssl:groups/0,1` / `ssl:eccs/0,1`
//!
//! Each expected value is pinned to OTP 29.0.5 (the `mise.toml` reference),
//! generated via `mise exec -- escript` and recorded inline.  Where DREAM's
//! rustls (ring provider) backend supports a strict subset of OTP's advertised
//! capabilities (groups / eccs / versions), the test asserts DREAM's HONEST
//! subset and documents the rustls gap -- it never fabricates OTP's larger
//! list.  See `docs/crates/dreamvm-bif-ssl.md`.
//!
//! Dispatch goes through `BifTable` directly (the same pattern as `oracle.rs`):
//! these answers are per-BIF behavioural facts that need no VM round-trip.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use dreamvm_bif_ssl::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Term builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    let a: Atom = s.parse().expect("valid atom");
    Term::atom(a)
}

fn list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, x| Term::cons(x, tail))
}

/// An Erlang charlist (`string()`) from ASCII bytes.
fn charlist(s: &str) -> Term {
    list(s.bytes().map(|b| Term::int(b as i64)).collect())
}

/// An `erl_cipher_suite()` map literal.
fn suite(kex: &str, cipher: &str, prf: &str) -> Term {
    Term::map_from_pairs(vec![
        (atom("key_exchange"), atom(kex)),
        (atom("cipher"), atom(cipher)),
        (atom("mac"), atom("aead")),
        (atom("prf"), atom(prf)),
    ])
}

// ---------------------------------------------------------------------------
// Dispatch helpers
// ---------------------------------------------------------------------------

fn call(table: &BifTable, func: &str, arity: u32, args: &[Term]) -> Result<Term, String> {
    let bif_ref = table
        .lookup("ssl", func, arity)
        .unwrap_or_else(|| panic!("ssl:{func}/{arity} must be registered in BifTable"));
    match table.dispatch(bif_ref, args) {
        Ok(NativeOutcome::Return(t)) => Ok(t),
        Ok(NativeOutcome::Trap(_)) => panic!("ssl:{func}/{arity} unexpectedly trapped"),
        Ok(other) => panic!("ssl:{func}/{arity} unexpected NativeOutcome: {other:?}"),
        Err(e) => match e.value.view() {
            ReprView::Atom(a) => Err(a.atom().as_str().to_string()),
            other => panic!("ssl:{func}/{arity} non-atom exception reason: {other:?}"),
        },
    }
}

fn ok(table: &BifTable, func: &str, arity: u32, args: &[Term]) -> Term {
    call(table, func, arity, args).unwrap_or_else(|e| panic!("ssl:{func}/{arity} raised {e}"))
}

/// Dispatch a call that must raise, returning the reason term.
///
/// Separate from `call` because that helper only renders atom reasons, and the
/// reasons here are tuples.
fn raised_reason(table: &BifTable, func: &str, arity: u32, args: &[Term]) -> Term {
    let bif_ref = table
        .lookup("ssl", func, arity)
        .unwrap_or_else(|| panic!("ssl:{func}/{arity} must be registered in BifTable"));
    match table.dispatch(bif_ref, args) {
        Err(e) => e.value,
        Ok(other) => panic!("ssl:{func}/{arity} must raise, returned {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// suite_to_str/1 + suite_to_openssl_str/1 -- OTP 29.0.5 verified
// ---------------------------------------------------------------------------

/// The 9 rustls-supported suites: (kex, cipher, prf, rfc_name, openssl_name).
/// Names pinned to OTP 29.0.5 `ssl:suite_to_str/1` + `suite_to_openssl_str/1`.
const SUITES: &[(&str, &str, &str, &str, &str)] = &[
    (
        "any",
        "aes_128_gcm",
        "sha256",
        "TLS_AES_128_GCM_SHA256",
        "TLS_AES_128_GCM_SHA256",
    ),
    (
        "any",
        "aes_256_gcm",
        "sha384",
        "TLS_AES_256_GCM_SHA384",
        "TLS_AES_256_GCM_SHA384",
    ),
    (
        "any",
        "chacha20_poly1305",
        "sha256",
        "TLS_CHACHA20_POLY1305_SHA256",
        "TLS_CHACHA20_POLY1305_SHA256",
    ),
    (
        "ecdhe_ecdsa",
        "aes_128_gcm",
        "sha256",
        "TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256",
        "ECDHE-ECDSA-AES128-GCM-SHA256",
    ),
    (
        "ecdhe_ecdsa",
        "aes_256_gcm",
        "sha384",
        "TLS_ECDHE_ECDSA_WITH_AES_256_GCM_SHA384",
        "ECDHE-ECDSA-AES256-GCM-SHA384",
    ),
    (
        "ecdhe_ecdsa",
        "chacha20_poly1305",
        "sha256",
        "TLS_ECDHE_ECDSA_WITH_CHACHA20_POLY1305_SHA256",
        "ECDHE-ECDSA-CHACHA20-POLY1305",
    ),
    (
        "ecdhe_rsa",
        "aes_128_gcm",
        "sha256",
        "TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256",
        "ECDHE-RSA-AES128-GCM-SHA256",
    ),
    (
        "ecdhe_rsa",
        "aes_256_gcm",
        "sha384",
        "TLS_ECDHE_RSA_WITH_AES_256_GCM_SHA384",
        "ECDHE-RSA-AES256-GCM-SHA384",
    ),
    (
        "ecdhe_rsa",
        "chacha20_poly1305",
        "sha256",
        "TLS_ECDHE_RSA_WITH_CHACHA20_POLY1305_SHA256",
        "ECDHE-RSA-CHACHA20-POLY1305",
    ),
];

#[test]
fn suite_to_str_matches_otp() {
    let table = BifTable::new();
    for &(kex, cipher, prf, rfc, _ossl) in SUITES {
        let got = ok(&table, "suite_to_str", 1, &[suite(kex, cipher, prf)]);
        assert_eq!(
            got,
            charlist(rfc),
            "suite_to_str for {kex}/{cipher}/{prf} must equal {rfc:?}"
        );
    }
}

#[test]
fn suite_to_openssl_str_matches_otp() {
    let table = BifTable::new();
    for &(kex, cipher, prf, _rfc, ossl) in SUITES {
        let got = ok(
            &table,
            "suite_to_openssl_str",
            1,
            &[suite(kex, cipher, prf)],
        );
        assert_eq!(
            got,
            charlist(ossl),
            "suite_to_openssl_str for {kex}/{cipher}/{prf} must equal {ossl:?}"
        );
    }
}

#[test]
fn suite_to_str_bad_map_raises_function_clause() {
    let table = BifTable::new();
    // A non-AEAD / non-map argument has no OTP clause -> function_clause.
    assert_eq!(
        call(&table, "suite_to_str", 1, &[atom("not_a_suite")]),
        Err("function_clause".to_string())
    );
    // An AEAD-shaped map for a suite DREAM does not know -> function_clause
    // (DREAM does not enumerate the legacy DHE / static-ECDH suites).
    let unknown = suite("dhe_dss", "aes_128_gcm", "sha256");
    assert_eq!(
        call(&table, "suite_to_str", 1, &[unknown]),
        Err("function_clause".to_string())
    );
}

// ---------------------------------------------------------------------------
// str_to_suite/1 -- OTP 29.0.5 verified (accepts BOTH RFC and OpenSSL names)
// ---------------------------------------------------------------------------

#[test]
fn str_to_suite_roundtrips_rfc_and_openssl() {
    let table = BifTable::new();
    for &(kex, cipher, prf, rfc, ossl) in SUITES {
        let want = suite(kex, cipher, prf);
        // RFC name decodes to the suite map.
        assert_eq!(
            ok(&table, "str_to_suite", 1, &[charlist(rfc)]),
            want,
            "str_to_suite({rfc:?}) must decode to the suite map"
        );
        // OpenSSL name decodes to the same map (OTP accepts both forms).
        assert_eq!(
            ok(&table, "str_to_suite", 1, &[charlist(ossl)]),
            want,
            "str_to_suite({ossl:?}) must decode to the suite map"
        );
    }
}

#[test]
fn str_to_suite_unknown_returns_not_recognized() {
    let table = BifTable::new();
    // OTP: ssl:str_to_suite("NOPE") -> {error, {not_recognized, "NOPE"}}
    // with the input charlist echoed back verbatim.
    let input = charlist("NOPE");
    let got = ok(&table, "str_to_suite", 1, std::slice::from_ref(&input));
    let want = Term::tuple(vec![
        atom("error"),
        Term::tuple(vec![atom("not_recognized"), input]),
    ]);
    assert_eq!(
        got, want,
        "unknown suite name must return {{error,{{not_recognized,Name}}}}"
    );
}

#[test]
fn str_to_suite_binary_input_echoes_input() {
    let table = BifTable::new();
    // OTP catches the non-charlist inside the parser and echoes it back:
    // ssl:str_to_suite(<<"TLS_AES_128_GCM_SHA256">>) ->
    //   {error, {not_recognized, <<"TLS_AES_128_GCM_SHA256">>}}
    let input = Term::binary(b"TLS_AES_128_GCM_SHA256".to_vec());
    let got = ok(&table, "str_to_suite", 1, std::slice::from_ref(&input));
    let want = Term::tuple(vec![
        atom("error"),
        Term::tuple(vec![atom("not_recognized"), input]),
    ]);
    assert_eq!(
        got, want,
        "binary input must be echoed back in the error tuple"
    );
}

// ---------------------------------------------------------------------------
// prepend_cipher_suites/2 + append_cipher_suites/2 -- OTP 29.0.5 verified
// ---------------------------------------------------------------------------

#[test]
fn prepend_cipher_suites_matches_otp() {
    let table = BifTable::new();
    let a = suite("any", "aes_128_gcm", "sha256");
    let b = suite("any", "aes_256_gcm", "sha384");
    let c = suite("ecdhe_rsa", "aes_128_gcm", "sha256");
    let suites = list(vec![a.clone(), b.clone(), c.clone()]);

    // OTP: prepend([B], [A,B,C]) -> [B,A,C] (B moved to head, dropped from tail).
    assert_eq!(
        ok(
            &table,
            "prepend_cipher_suites",
            2,
            &[list(vec![b.clone()]), suites.clone()]
        ),
        list(vec![b.clone(), a.clone(), c.clone()]),
    );
    // OTP: prepend([C,A], [A,B,C]) -> [C,A,B] (Preferred order preserved).
    assert_eq!(
        ok(
            &table,
            "prepend_cipher_suites",
            2,
            &[list(vec![c.clone(), a.clone()]), suites.clone()]
        ),
        list(vec![c.clone(), a.clone(), b.clone()]),
    );
    // OTP: prepend([B], [A,C]) -> [B,A,C] (B absent from Suites, still prepended).
    assert_eq!(
        ok(
            &table,
            "prepend_cipher_suites",
            2,
            &[list(vec![b.clone()]), list(vec![a.clone(), c.clone()])]
        ),
        list(vec![b, a, c]),
    );
}

#[test]
fn append_cipher_suites_matches_otp() {
    let table = BifTable::new();
    let a = suite("any", "aes_128_gcm", "sha256");
    let b = suite("any", "aes_256_gcm", "sha384");
    let c = suite("ecdhe_rsa", "aes_128_gcm", "sha256");
    let suites = list(vec![a.clone(), b.clone(), c.clone()]);

    // OTP: append([A], [A,B,C]) -> [B,C,A] (A removed then re-appended at tail).
    assert_eq!(
        ok(
            &table,
            "append_cipher_suites",
            2,
            &[list(vec![a.clone()]), suites]
        ),
        list(vec![b, c, a]),
    );
}

// ---------------------------------------------------------------------------
// versions/0 -- DREAM's honest support set, OTP-shaped
// ---------------------------------------------------------------------------

#[test]
fn versions_reports_dream_support_set() {
    let table = BifTable::new();
    let got = ok(&table, "versions", 0, &[]);

    // DREAM supports tlsv1.3 + tlsv1.2 (rustls); the shape matches OTP's
    // `ssl:versions/0` proplist. DREAM's `available`/`implemented` honestly
    // omit the deprecated tlsv1.1/tlsv1 OTP still lists -- rustls cannot speak
    // them. The proplist keys and order match OTP.
    let entry = |k: &str, v: Term| Term::tuple(vec![atom(k), v]);
    let vsns = list(vec![atom("tlsv1.3"), atom("tlsv1.2")]);
    let want = list(vec![
        entry("ssl_app", charlist("11.7.1")),
        entry("supported", vsns.clone()),
        entry("supported_dtls", Term::nil()),
        entry("available", vsns.clone()),
        entry("available_dtls", Term::nil()),
        entry("implemented", vsns),
        entry("implemented_dtls", Term::nil()),
    ]);
    assert_eq!(got, want);
}

// ---------------------------------------------------------------------------
// groups/0,1 + eccs/0,1 -- DREAM's honest rustls-backed set
// ---------------------------------------------------------------------------

#[test]
fn groups_reports_pq_hybrid_lead_then_classical_fallback() {
    let table = BifTable::new();
    // OTP 29.0.5 default (verified via `mise exec -- erl`, ssl:groups(default))
    // LEADS with the PQ hybrid x25519mlkem768, then x25519, x448, secp521r1,
    // secp384r1, secp256r1, brainpoolP{512,384,256}r1tls13.
    //
    // DREAM now MATCHES that lead: `crate::pq_kx` implements x25519mlkem768 as a
    // custom rustls SupportedKxGroup (ML-KEM-768 via the RustCrypto `ml-kem`
    // crate + rustls's ring X25519), prepended to the ring group set. So DREAM
    // offers, in order: [x25519mlkem768, x25519, secp384r1, secp256r1]. The
    // classical tail is still honestly narrower than OTP's (no x448 / brainpool /
    // ffdhe -- a rustls ring limitation), but the post-quantum lead now matches.
    // If that classical tail ever widens, this test AND the PQ block in tls.rs
    // and `docs/crates/dreamvm-bif-ssl.md` must update together.
    let want = list(vec![
        atom("x25519mlkem768"),
        atom("x25519"),
        atom("secp384r1"),
        atom("secp256r1"),
    ]);
    assert_eq!(ok(&table, "groups", 0, &[]), want.clone());
    assert_eq!(ok(&table, "groups", 1, &[atom("default")]), want);
    // groups(Other) has no OTP clause -> function_clause.
    assert_eq!(
        call(&table, "groups", 1, &[atom("bogus")]),
        Err("function_clause".to_string())
    );
}

#[test]
fn eccs_reports_rustls_backed_set_and_tls13_error() {
    let table = BifTable::new();
    let want = list(vec![atom("x25519"), atom("secp384r1"), atom("secp256r1")]);
    assert_eq!(ok(&table, "eccs", 0, &[]), want.clone());
    assert_eq!(ok(&table, "eccs", 1, &[atom("tlsv1.2")]), want);

    // TLS 1.3 negotiates curves through `supported_groups`, not the ECC
    // extension, so OTP has no answer to give. It *raises* rather than
    // returning an error tuple: the clause body is `erlang:error/1`, so a
    // caller writing `Curves = ssl:eccs(V)` gets an exception, never a term it
    // would have to inspect.
    //
    // Probed against the `mise.toml`-pinned OTP 29:
    //   ssl:eccs('tlsv1.3') -> RAISED error:{badarg,not_sup_in,'tlsv1.3'}
    //   ssl:eccs(bogus)     -> RAISED error:{badarg,bogus}
    let want_reason = Term::tuple(vec![atom("badarg"), atom("not_sup_in"), atom("tlsv1.3")]);
    assert_eq!(
        raised_reason(&table, "eccs", 1, &[atom("tlsv1.3")]),
        want_reason
    );
}
