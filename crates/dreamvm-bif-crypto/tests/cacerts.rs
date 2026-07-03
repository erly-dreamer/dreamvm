//! `public_key:cacerts_get/0` + `cacerts_load/0,1` + `cacerts_clear/0`
//! differential tests.
//!
//! ## What this proves
//!
//! `ssl`'s `{cacerts, public_key:cacerts_get()}` (and the OTP-25 `verify_peer`
//! defaults) depend on `public_key:cacerts_get/0` returning the OS trust store
//! as a list of `combined_cert()` records (`{cert, Der, OtpCert}`). These tests
//! pin DREAM's return shape + load semantics against OTP 29.0.1 (mise-pinned).
//!
//! ## Method (ADR 0008 differential)
//!
//! The expected values below are probed from OTP 29.0.1:
//!
//! ```erlang
//! public_key:cacerts_clear(),
//! ok = public_key:cacerts_load(["tests/fixtures/cacerts_bundle.pem"]),
//! Certs = public_key:cacerts_get(),
//! length(Certs).                                    %% => 2
//! [element(1,C) || C <- Certs].                     %% => [cert, cert]
//! [tuple_size(C) || C <- Certs].                    %% => [3, 3]
//! [element(1, element(3, C)) || C <- Certs].        %% => ['OTPCertificate', ...]
//! %% Subject CNs (reverse of bundle order -- OTP folds with a prepend):
//! %% => [<<"DreamFixtureCA-Two">>, <<"DreamFixtureCA-One">>]
//! public_key:cacerts_load(["/no/such.pem"]).        %% => {error, enoent}
//! ```
//!
//! OTP source: `lib/public_key/src/pubkey_os_cacerts.erl` (`get/0`, `load/1`,
//! `clear/0`, `decode_result/1`), `lib/public_key/src/public_key.erl`
//! (`cacerts_get/0`, `cacerts_load/1`, `cacerts_clear/0`).
//!
//! ## Fixture provenance
//!
//! `tests/fixtures/cacerts_bundle.pem` is two self-signed RSA-2048 CA certs
//! generated hermetically with OpenSSL 3.6.2:
//!
//! ```sh
//! openssl req -x509 -newkey rsa:2048 -nodes -keyout /dev/null -out c1.pem \
//!   -days 3650 -subj "/CN=DreamFixtureCA-One"
//! openssl req -x509 -newkey rsa:2048 -nodes -keyout /dev/null -out c2.pem \
//!   -days 3650 -subj "/CN=DreamFixtureCA-Two"
//! cat c1.pem c2.pem > cacerts_bundle.pem
//! ```
//!
//! No external network; the certs are throwaway CAs used only to assert the
//! load/decode shape. Subjects are fixed; serials/keys are random but
//! irrelevant to the assertions (count, tags, subject-CN ordering).

use std::sync::{Mutex, MutexGuard, OnceLock};

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

/// The cacerts cache is process-global, so these tests must not run their
/// mutating sequences concurrently. A shared lock serialises them (the test
/// binary still runs other crate tests in parallel).
fn cache_guard() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------------------
// Dispatch helper
// ---------------------------------------------------------------------------

fn dispatch(tbl: &BifTable, func: &str, args: &[Term]) -> Result<Term, Exception> {
    let arity = args.len() as u32;
    let bif = tbl
        .lookup("public_key", func, arity)
        .unwrap_or_else(|| panic!("public_key:{func}/{arity} must be registered"));
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => Ok(t),
        Ok(_) => panic!("public_key:{func}/{arity} must not trap"),
        Err(e) => Err(e),
    }
}

fn term_ok(tbl: &BifTable, func: &str, args: &[Term]) -> Term {
    dispatch(tbl, func, args).unwrap_or_else(|e| panic!("{func} raised: {e:?}"))
}

fn atom_str(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
        _ => None,
    }
}

fn list_to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => return out,
            ReprView::Cons(h, tl) => {
                out.push(h.clone());
                cur = tl.clone();
            }
            _ => panic!("improper list: {t:?}"),
        }
    }
}

fn fixture_path() -> String {
    format!(
        "{}/tests/fixtures/cacerts_bundle.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn pathlist(paths: &[&str]) -> Term {
    paths.iter().rev().fold(Term::nil(), |tail, p| {
        Term::cons(Term::binary(p.as_bytes().to_vec()), tail)
    })
}

/// Pull the subject CommonName (UTF8 / printable) out of an `'OTPCertificate'`
/// record produced by DREAM's `decode_cert`. The subject is the 7th field of
/// the `'OTPTBSCertificate'` record (element 6 in `tbsCertificate`), an
/// `{rdnSequence, [[#'AttributeTypeAndValue'{type={2,5,4,3}, value=CN}]]}`.
fn subject_cn(cert: &Term) -> Option<String> {
    // cert = {cert, Der, OtpCert}
    let otp = match cert.view() {
        ReprView::Tuple(e) if e.len() == 3 => e[2].clone(),
        _ => return None,
    };
    // OtpCert = {'OTPCertificate', TBS, _, _}; TBS field 6 (0-based 5) is subject.
    let tbs = match otp.view() {
        ReprView::Tuple(e) if e.len() == 4 => e[1].clone(),
        _ => return None,
    };
    // TBS = {'OTPTBSCertificate', version, serial, sig, issuer, validity, subject, ...}
    // tag(0) ver(1) serial(2) sig(3) issuer(4) validity(5) subject(6)
    let subject = match tbs.view() {
        ReprView::Tuple(e) if e.len() >= 7 => e[6].clone(),
        _ => return None,
    };
    // subject = {rdnSequence, [[{'AttributeTypeAndValue', {2,5,4,3}, Value}]]}
    let rdn_seq = match subject.view() {
        ReprView::Tuple(e) if e.len() == 2 => e[1].clone(),
        _ => return None,
    };
    for rdn in list_to_vec(&rdn_seq) {
        for atv in list_to_vec(&rdn) {
            if let ReprView::Tuple(e) = atv.view()
                && e.len() == 3
                && is_cn_oid(&e[1])
            {
                return value_string(&e[2]);
            }
        }
    }
    None
}

fn is_cn_oid(t: &Term) -> bool {
    // {2, 5, 4, 3}
    match t.view() {
        ReprView::Tuple(e) if e.len() == 4 => {
            let ints: Vec<i64> = e
                .iter()
                .filter_map(|x| match x.view() {
                    ReprView::Int(n) => Some(n),
                    _ => None,
                })
                .collect();
            ints == [2, 5, 4, 3]
        }
        _ => false,
    }
}

/// A DN attribute value is `{utf8String, Bin}` / `{printableString, Str}` etc.
/// Extract the inner string as bytes -> String.
fn value_string(t: &Term) -> Option<String> {
    match t.view() {
        ReprView::Tuple(e) if e.len() == 2 => match e[1].view() {
            ReprView::Binary(b) => String::from_utf8(b.to_vec()).ok(),
            ReprView::Nil | ReprView::Cons(_, _) => charlist_to_string(&e[1]),
            _ => None,
        },
        ReprView::Binary(b) => String::from_utf8(b.to_vec()).ok(),
        _ => None,
    }
}

fn charlist_to_string(t: &Term) -> Option<String> {
    let mut s = String::new();
    for ch in list_to_vec(t) {
        match ch.view() {
            ReprView::Int(n) if (0..=0x10FFFF).contains(&n) => s.push(char::from_u32(n as u32)?),
            _ => return None,
        }
    }
    Some(s)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// `cacerts_load/1` over a fixture bundle, then `cacerts_get/0` returns the
/// `[#cert{}]` list with OTP's exact shape and reverse-of-bundle ordering.
#[test]
fn cacerts_load_then_get_matches_otp_shape_and_order() {
    let _guard = cache_guard();
    let tbl = BifTable::new();
    // Clear first so the global cache from any prior test does not leak.
    let _ = term_ok(&tbl, "cacerts_clear", &[]);

    let load = term_ok(&tbl, "cacerts_load", &[pathlist(&[&fixture_path()])]);
    assert_eq!(
        atom_str(&load).as_deref(),
        Some("ok"),
        "cacerts_load/1 over the fixture must return ok, got {load:?}"
    );

    let certs = term_ok(&tbl, "cacerts_get", &[]);
    let v = list_to_vec(&certs);
    assert_eq!(v.len(), 2, "fixture bundle has 2 certs; OTP returns 2");

    for cert in &v {
        match cert.view() {
            ReprView::Tuple(e) if e.len() == 3 => {
                assert_eq!(
                    atom_str(&e[0]).as_deref(),
                    Some("cert"),
                    "#cert{{}} record tag must be `cert`"
                );
                assert!(
                    matches!(e[1].view(), ReprView::Binary(_)),
                    "#cert.der must be a DER binary"
                );
                match e[2].view() {
                    ReprView::Tuple(otp) if otp.len() == 4 => assert_eq!(
                        atom_str(&otp[0]).as_deref(),
                        Some("OTPCertificate"),
                        "#cert.otp must be an 'OTPCertificate' record (arity 4)"
                    ),
                    other => panic!("#cert.otp must be a 4-tuple, got {other:?}"),
                }
            }
            other => panic!("each element must be a {{cert, Der, Otp}} 3-tuple, got {other:?}"),
        }
    }

    // OTP folds with a prepend, so the order is the reverse of the bundle.
    let cns: Vec<String> = v.iter().filter_map(subject_cn).collect();
    assert_eq!(
        cns,
        vec![
            "DreamFixtureCA-Two".to_string(),
            "DreamFixtureCA-One".to_string()
        ],
        "subject CNs must be reverse-of-bundle order, matching OTP's foldl prepend"
    );
}

/// `cacerts_load/1` over a path that does not exist returns `{error, enoent}`,
/// matching OTP's `load/1` default running error.
#[test]
fn cacerts_load_missing_path_returns_enoent() {
    let _guard = cache_guard();
    let tbl = BifTable::new();
    let res = term_ok(
        &tbl,
        "cacerts_load",
        &[pathlist(&["/no/such/dreamvm-cacerts-fixture.pem"])],
    );
    match res.view() {
        ReprView::Tuple(e) if e.len() == 2 => {
            assert_eq!(atom_str(&e[0]).as_deref(), Some("error"));
            assert_eq!(
                atom_str(&e[1]).as_deref(),
                Some("enoent"),
                "missing path -> {{error, enoent}} (OTP load/1 default)"
            );
        }
        other => panic!("expected {{error, enoent}}, got {other:?}"),
    }
}

/// `cacerts_clear/0` returns `true` when a cache exists, `false` otherwise.
/// Matches OTP's `persistent_term:erase/1` boolean.
#[test]
fn cacerts_clear_boolean_semantics() {
    let _guard = cache_guard();
    let tbl = BifTable::new();
    // Ensure a clean slate.
    let _ = term_ok(&tbl, "cacerts_clear", &[]);
    let after_empty = term_ok(&tbl, "cacerts_clear", &[]);
    assert_eq!(
        atom_str(&after_empty).as_deref(),
        Some("false"),
        "clear with no cache -> false"
    );

    // Load, then clear -> true.
    let _ = term_ok(&tbl, "cacerts_load", &[pathlist(&[&fixture_path()])]);
    let after_load = term_ok(&tbl, "cacerts_clear", &[]);
    assert_eq!(
        atom_str(&after_load).as_deref(),
        Some("true"),
        "clear after load -> true"
    );
}

/// `cacerts_load/1` with a bad-typed `Paths` argument raises `badarg`
/// (not a charlist/binary list).
#[test]
fn cacerts_load_badarg_on_non_path_list() {
    let _guard = cache_guard();
    let tbl = BifTable::new();
    let bad = Term::atom(Atom::from_utf8(b"not_a_list").unwrap());
    match dispatch(&tbl, "cacerts_load", &[bad]) {
        Err(Exception { value, .. }) => {
            assert_eq!(
                atom_str(&value).as_deref(),
                Some("badarg"),
                "non-list Paths -> badarg"
            );
        }
        Ok(t) => panic!("expected badarg exception, got {t:?}"),
    }
}
