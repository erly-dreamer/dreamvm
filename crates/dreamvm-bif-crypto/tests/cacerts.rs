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
//! ok = public_key:cacerts_load("tests/fixtures/cacerts_bundle.pem"),
//! Certs = public_key:cacerts_get(),
//! length(Certs).                                    %% => 2
//! [element(1,C) || C <- Certs].                     %% => [cert, cert]
//! [tuple_size(C) || C <- Certs].                    %% => [3, 3]
//! [element(1, element(3, C)) || C <- Certs].        %% => ['OTPCertificate', ...]
//! %% Subject CNs (reverse of bundle order -- OTP folds with a prepend):
//! %% => [<<"DreamFixtureCA-Two">>, <<"DreamFixtureCA-One">>]
//! public_key:cacerts_load("/no/such.pem").          %% => {error, enoent}
//! public_key:cacerts_load("empty-directory").       %% => {error, no_cacerts_found}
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

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;
use rustls_pemfile::Item;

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

fn binary_path(path: &str) -> Term {
    Term::binary(path.as_bytes().to_vec())
}

fn charlist_path(path: &str) -> Term {
    path.bytes().rev().fold(Term::nil(), |tail, byte| {
        Term::cons(Term::int(byte.into()), tail)
    })
}

fn error_reason(term: &Term) -> Option<String> {
    match term.view() {
        ReprView::Tuple(elements) if elements.len() == 2 => {
            if atom_str(&elements[0]).as_deref() == Some("error") {
                atom_str(&elements[1])
            } else {
                None
            }
        }
        _ => None,
    }
}

fn cert_ders(term: &Term) -> Vec<Vec<u8>> {
    list_to_vec(term)
        .into_iter()
        .map(|cert| match cert.view() {
            ReprView::Tuple(elements) if elements.len() == 3 => match elements[1].view() {
                ReprView::Binary(der) => der.to_vec(),
                other => panic!("#cert.der must be a binary, got {other:?}"),
            },
            other => panic!("expected a #cert record, got {other:?}"),
        })
        .collect()
}

fn pem_certificate_ders(mut bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut ders = Vec::new();
    loop {
        match rustls_pemfile::read_one_from_slice(bytes) {
            Ok(Some((item, rest))) => {
                bytes = rest;
                if let Item::X509Certificate(cert) = item {
                    ders.push(cert.as_ref().to_vec());
                }
            }
            Ok(None) => return ders,
            Err(error) => panic!("test PEM must parse: {error:?}"),
        }
    }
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
    let tbl = BifTable::new();
    // Clear first so a prior direct call on this test thread cannot leak.
    let _ = term_ok(&tbl, "cacerts_clear", &[]);

    let load = term_ok(&tbl, "cacerts_load", &[binary_path(&fixture_path())]);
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
                    ReprView::Tuple(otp) if otp.len() == 4 => {
                        assert_eq!(
                            atom_str(&otp[0]).as_deref(),
                            Some("OTPCertificate"),
                            "#cert.otp must be an 'OTPCertificate' record (arity 4)"
                        );
                        let ReprView::Tuple(tbs) = otp[1].view() else {
                            panic!("#cert.otp tbsCertificate must be a tuple")
                        };
                        let ReprView::Tuple(signature) = tbs[3].view() else {
                            panic!("#cert.otp signature must be a tuple")
                        };
                        assert_eq!(
                            atom_str(&signature[0]).as_deref(),
                            Some("SignatureAlgorithm"),
                            "cacerts_get must use pkix_decode_cert(Der, otp), not the bare OTPCertificate decoder"
                        );
                        let ReprView::Tuple(spki) = tbs[7].view() else {
                            panic!("#cert.otp subjectPublicKeyInfo must be a tuple")
                        };
                        assert_eq!(
                            atom_str(&spki[0]).as_deref(),
                            Some("OTPSubjectPublicKeyInfo"),
                            "cacerts_get must return the deep OTP certificate shape"
                        );
                    }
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
    let tbl = BifTable::new();
    let res = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path("/no/such/dreamvm-cacerts-fixture.pem")],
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
    let _ = term_ok(&tbl, "cacerts_load", &[binary_path(&fixture_path())]);
    let after_load = term_ok(&tbl, "cacerts_clear", &[]);
    assert_eq!(
        atom_str(&after_load).as_deref(),
        Some("true"),
        "clear after load -> true"
    );
}

/// `cacerts_load/1` with a value that is neither a filename charlist nor a
/// filename binary raises `badarg`.
#[test]
fn cacerts_load_badarg_on_non_path_list() {
    let tbl = BifTable::new();
    let bad = Term::atom(Atom::from_utf8(b"not_a_list").unwrap());
    match dispatch(&tbl, "cacerts_load", &[bad]) {
        Err(Exception { value, .. }) => {
            assert_eq!(
                atom_str(&value).as_deref(),
                Some("badarg"),
                "non-filename Path -> badarg"
            );
        }
        Ok(t) => panic!("expected badarg exception, got {t:?}"),
    }
}

/// OTP's public `public_key:cacerts_load/1` accepts one `filename_all()`.
/// The list-of-paths form belongs to the private `pubkey_os_cacerts:load/1`.
#[test]
fn cacerts_load_accepts_one_filename_not_a_path_list() {
    let tbl = BifTable::new();
    let path = fixture_path();

    assert_eq!(
        atom_str(&term_ok(&tbl, "cacerts_load", &[binary_path(&path)])).as_deref(),
        Some("ok")
    );
    assert_eq!(
        atom_str(&term_ok(&tbl, "cacerts_load", &[charlist_path(&path)])).as_deref(),
        Some("ok")
    );

    let private_shape = Term::cons(binary_path(&path), Term::nil());
    let error = dispatch(&tbl, "cacerts_load", &[private_shape])
        .expect_err("a list of filenames is not the public API shape");
    assert_eq!(atom_str(&error.value).as_deref(), Some("badarg"));
}

/// Unix `filename_all()` binaries are native path bytes, not UTF-8 strings.
#[cfg(unix)]
#[test]
fn cacerts_load_accepts_non_utf8_filename_binary() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    let temp = tempfile::tempdir().expect("temporary CA directory");
    let filename = std::ffi::OsString::from_vec(b"fixture-\xff.pem".to_vec());
    let path = temp.path().join(filename);
    std::fs::write(&path, include_bytes!("fixtures/pubkey_sweep/cert_rsa.pem")).unwrap();

    let tbl = BifTable::new();
    let load = term_ok(
        &tbl,
        "cacerts_load",
        &[Term::binary(path.as_os_str().as_bytes().to_vec())],
    );
    assert_eq!(atom_str(&load).as_deref(), Some("ok"));
    assert_eq!(cert_ders(&term_ok(&tbl, "cacerts_get", &[])).len(), 1);
}

/// OTP's directory loader applies the unanchored `.*\\.pem` basename regex,
/// does not recurse, and prepends each file's certificates to the accumulator.
#[test]
fn cacerts_directory_filter_and_order_match_otp() {
    let temp = tempfile::tempdir().expect("temporary CA directory");
    let root = temp.path();
    let bundle = include_bytes!("fixtures/cacerts_bundle.pem");
    let third = include_bytes!("fixtures/pubkey_sweep/cert_rsa.pem");

    std::fs::write(root.join("a.pem"), bundle).unwrap();
    std::fs::write(root.join("b.pem"), third).unwrap();
    std::fs::write(root.join("included.pem.bak"), third).unwrap();
    std::fs::write(root.join("ignored.crt"), third).unwrap();
    std::fs::write(root.join("ignored.PEM"), third).unwrap();
    std::fs::write(root.join("malformed.pem"), b"not a PEM file").unwrap();
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(root.join("nested/ignored.pem"), third).unwrap();

    // `filelib:fold_files/5` traverses `file:list_dir/1` order and evaluates
    // `FileCerts ++ Acc`. `read_dir` exposes the same host traversal order to
    // DREAM, so compute the oracle fold from that sequence.
    let mut expected = Vec::new();
    for entry in std::fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        if !entry.path().is_file()
            || !entry
                .file_name()
                .as_encoded_bytes()
                .windows(4)
                .any(|window| window == b".pem")
        {
            continue;
        }
        let mut file_ders = pem_certificate_ders(&std::fs::read(entry.path()).unwrap());
        file_ders.extend(expected);
        expected = file_ders;
    }
    assert_eq!(
        expected.len(),
        4,
        "only matching, non-recursive PEM files count"
    );

    let tbl = BifTable::new();
    let load = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path(root.to_str().expect("UTF-8 temp path"))],
    );
    assert_eq!(atom_str(&load).as_deref(), Some("ok"));
    let actual = cert_ders(&term_ok(&tbl, "cacerts_get", &[]));
    assert_eq!(actual, expected);
}

/// Direct files and directory entries intentionally have different error
/// handling in OTP's `pubkey_os_cacerts`: an unusable direct file maps to
/// `enoent`, while a directory with no usable certificates reports
/// `no_cacerts_found`.
#[test]
fn cacerts_malformed_file_errors_match_otp() {
    let temp = tempfile::tempdir().expect("temporary CA directory");
    let malformed = temp.path().join("malformed.pem");
    std::fs::write(&malformed, b"not a PEM file").unwrap();
    let tbl = BifTable::new();

    let direct = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path(malformed.to_str().unwrap())],
    );
    assert_eq!(error_reason(&direct).as_deref(), Some("enoent"));

    let directory = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path(temp.path().to_str().unwrap())],
    );
    assert_eq!(
        error_reason(&directory).as_deref(),
        Some("no_cacerts_found")
    );
}

/// In OTP's directory path, one invalid certificate makes the file callback
/// fail and preserves the prior accumulator. The direct-file path instead
/// drops the invalid certificate and keeps valid siblings.
#[test]
fn cacerts_directory_skips_a_file_with_invalid_certificate_der() {
    const INVALID_CERT: &[u8] = b"-----BEGIN CERTIFICATE-----\nAQID\n-----END CERTIFICATE-----\n";

    let temp = tempfile::tempdir().expect("temporary CA directory");
    let mixed = temp.path().join("mixed.pem");
    let mut bytes = INVALID_CERT.to_vec();
    bytes.extend_from_slice(include_bytes!("fixtures/pubkey_sweep/cert_rsa.pem"));
    std::fs::write(&mixed, bytes).unwrap();
    let tbl = BifTable::new();

    let direct = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path(mixed.to_str().unwrap())],
    );
    assert_eq!(atom_str(&direct).as_deref(), Some("ok"));
    assert_eq!(cert_ders(&term_ok(&tbl, "cacerts_get", &[])).len(), 1);

    let directory = term_ok(
        &tbl,
        "cacerts_load",
        &[binary_path(temp.path().to_str().unwrap())],
    );
    assert_eq!(
        error_reason(&directory).as_deref(),
        Some("no_cacerts_found")
    );
}
