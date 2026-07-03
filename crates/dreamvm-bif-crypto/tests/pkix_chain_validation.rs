//! `public_key:pkix_path_validation/3` per-link signature differential.
//!
//! ## What this proves
//!
//! `pkix_path_validation/3` (and `pkix_verify/2`, `pkix_is_issuer/2`) are
//! pure-BEAM OTP code; the only *native* work DREAM does for a chain is:
//!
//!   1. `public_key:pem_decode/1` / `der_decode('OTPCertificate', _)` -- ASN.1
//!      decode of each cert (shape pinned by `pki.rs` unit tests), and
//!   2. `crypto:verify/{5,6}` -- the per-link signature check.
//!
//! Tracing OTP 29.0.1 (`public_key:pkix_path_validation/3` ->
//! `pubkey_cert:validate_signature/6` -> `verify_signature/4` ->
//! `pubkey_cert:verify_data/1` -> `crypto:verify/6`) the per-certificate
//! signature check OTP runs is exactly:
//!
//! ```erlang
//! crypto:verify(ecdsa, DigestType, TbsDerSlice, Signature, [IssuerPoint, Curve])
//! ```
//!
//! where `TbsDerSlice` is the cert's *original* TBS bytes sliced from the DER
//! (NOT a re-encode -- `pubkey_cert:encoded_tbs_cert/1`), `DigestType` is the
//! cert's signature digest, and `[IssuerPoint, Curve]` is the issuer's SPKI.
//!
//! This test drives that exact native leaf for every link of a real 3-cert
//! chain (root -> intermediate -> leaf) and asserts the result matches OTP:
//!
//!   * leaf verifies `true` against the intermediate's key,
//!   * intermediate verifies `true` against the root's key,
//!   * root self-verifies `true`,
//!   * leaf verifies `false` against the *root's* key (the wrong-issuer
//!     discrimination `pkix_path_validation` relies on to reject a chain that
//!     does not actually link -- the foundation of `{bad_cert, invalid_signature}`
//!     and chain-building), and
//!   * a tampered TBS verifies `false` against the correct issuer (the
//!     `{bad_cert, invalid_signature}` path proper).
//!
//! A spurious `true` on any negative would silently let DREAM accept a chain
//! OTP rejects -- the loudest possible BEAM-compat break for PKI.
//!
//! ## Scope note (honesty per the task)
//!
//! The chain-*walking* logic, the `{ok, {PublicKeyInfo, PolicyTree}}` result
//! shape, and the `bad_cert` reason atoms (`cert_expired`, `invalid_issuer`,
//! `unknown_ca`, `name_not_permitted`, ...) all live in OTP's loaded
//! `public_key.beam` / `pubkey_cert.beam`; they are NOT native to this crate
//! and run on DREAM as ordinary bytecode. This test pins the native leaf those
//! modules bottom out on -- the one place a chain check can silently diverge
//! from C BEAM at the crypto layer.
//!
//! ## Fixture provenance
//!
//! `tests/fixtures/pkix_chain.pem` is a hermetic ECDSA P-256 chain generated
//! with OpenSSL 3.x (no network):
//!
//! ```sh
//! # root CA (self-signed)
//! openssl ecparam -name prime256v1 -genkey -noout -out root.key
//! openssl req -x509 -new -key root.key -sha256 -days 3650 -subj "/CN=DreamPkixRoot" \
//!   -addext "basicConstraints=critical,CA:TRUE" \
//!   -addext "keyUsage=critical,keyCertSign,cRLSign" -out root.pem
//! # intermediate CA (signed by root, pathlen:0)
//! openssl ecparam -name prime256v1 -genkey -noout -out int.key
//! openssl req -new -key int.key -subj "/CN=DreamPkixIntermediate" -out int.csr
//! openssl x509 -req -in int.csr -CA root.pem -CAkey root.key -CAcreateserial \
//!   -days 3650 -sha256 -extfile <(printf \
//!   "basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always") \
//!   -out int.pem
//! # leaf (signed by intermediate)
//! openssl ecparam -name prime256v1 -genkey -noout -out leaf.key
//! openssl req -new -key leaf.key -subj "/CN=dream.example.com" -out leaf.csr
//! openssl x509 -req -in leaf.csr -CA int.pem -CAkey int.key -CAcreateserial \
//!   -days 3650 -sha256 -extfile <(printf \
//!   "basicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature\nsubjectAltName=DNS:dream.example.com\nsubjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always") \
//!   -out leaf.pem
//! cat root.pem int.pem leaf.pem > pkix_chain.pem
//! ```
//!
//! `openssl verify -CAfile root.pem -untrusted int.pem leaf.pem` => `leaf.pem: OK`,
//! and OTP 29.0.1 `public_key:pkix_path_validation(RootDer, [IntDer, LeafDer], [])`
//! => `{ok, {...}}`.
//!
//! ## Per-link oracle provenance
//!
//! The `(TBS, Signature, IssuerPoint)` triples below are captured from OTP
//! 29.0.1 by replicating `pubkey_cert:verify_data/1` over each cert and pulling
//! the issuer's `#'ECPoint'{}` from `pkix_decode_cert(_, otp)`. Each triple was
//! confirmed against OTP `crypto:verify/5` on the producing node before capture:
//! `leaf_vs_int=true`, `int_vs_root=true`, `root_self=true`, `leaf_vs_root=false`,
//! `leaf_tampered_vs_int=false`.

use dreamvm_bif_crypto::BifTable;
use dreamvm_error::{Exception, NativeOutcome};
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("hex"))
        .collect()
}
fn atom(s: &str) -> Term {
    Term::atom(s.parse::<Atom>().expect("atom"))
}
fn bin(b: Vec<u8>) -> Term {
    Term::binary(b)
}
fn list2(a: Term, b: Term) -> Term {
    Term::cons(a, Term::cons(b, Term::nil()))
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
            _ => panic!("improper list"),
        }
    }
}

/// Drive `crypto:verify/5`; return the boolean or the raised exception value.
fn verify5(tbl: &BifTable, args: &[Term]) -> Result<bool, Term> {
    let bif = tbl
        .lookup("crypto", "verify", 5)
        .expect("crypto:verify/5 registered");
    match tbl.dispatch(bif, args) {
        Ok(NativeOutcome::Return(t)) => match t.view() {
            ReprView::Atom(a) if a.atom().as_str() == "true" => Ok(true),
            ReprView::Atom(a) if a.atom().as_str() == "false" => Ok(false),
            other => panic!("crypto:verify/5 returned non-boolean: {other:?}"),
        },
        Ok(_) => panic!("crypto:verify/5 must not trap"),
        Err(Exception { value, .. }) => Err(value),
    }
}

/// One per-certificate signature check, exactly as `pkix_path_validation` runs
/// it: `crypto:verify(ecdsa, Digest, Tbs, Sig, [IssuerPoint, Curve])`.
fn verify_link(
    tbl: &BifTable,
    digest: &str,
    tbs: &str,
    sig: &str,
    point: &str,
) -> Result<bool, Term> {
    verify5(
        tbl,
        &[
            atom("ecdsa"),
            atom(digest),
            bin(hex(tbs)),
            bin(hex(sig)),
            list2(bin(hex(point)), atom("secp256r1")),
        ],
    )
}

// --- root -> intermediate -> leaf, all ECDSA P-256 / SHA-256 ---

const LEAF_TBS: &str = "30820161a0030201020213514c932d7244793a2b5493c70521689b48b422300a06082a8648ce3d0403023020311e301c06035504030c15447265616d506b6978496e7465726d656469617465301e170d3236303631393137343931395a170d3336303631363137343931395a301c311a301806035504030c11647265616d2e6578616d706c652e636f6d3059301306072a8648ce3d020106082a8648ce3d030107034200041cec72382996ec378b42bdd5875df37ade4b341cf4daaf24f92ee27dfa453c89800d051f5d5d2e821acc900169152fc5fccdc019041e1705e6ddd45e78e61ad4a37e307c300c0603551d130101ff04023000300e0603551d0f0101ff040403020780301c0603551d11041530138211647265616d2e6578616d706c652e636f6d301d0603551d0e04160414a9e50dae7d63b95baf48bcfe75b2bd6cd5dee732301f0603551d23041830168014601b372ebdf79d40cfe7851215fe1adf6abd90d3";
const LEAF_SIG: &str = "3046022100b89666b77c5da1dedb14c3fc7ae34da2475dd00efcd527f5768e9d19d6849c8b022100805446f68b3a48d9d56b7d39a74414ad7858046e4936f7038c918089cd48eb71";

const INT_TBS: &str = "30820146a00302010202143aa3d994672b6a9e6f68f46c71b0db001158132d300a06082a8648ce3d04030230183116301406035504030c0d447265616d506b6978526f6f74301e170d3236303631393137343931395a170d3336303631363137343931395a3020311e301c06035504030c15447265616d506b6978496e7465726d6564696174653059301306072a8648ce3d020106082a8648ce3d03010703420004a600d7a9475056ed7412f86ac2f3eed1c295c16cb60b092125a596e8e06c0ceb3fb198c48a68949d68a6ea5eafb627d10a93e9300d9ffa05ee042fba396fbca1a366306430120603551d130101ff040830060101ff020100300e0603551d0f0101ff040403020106301d0603551d0e04160414601b372ebdf79d40cfe7851215fe1adf6abd90d3301f0603551d230418301680147b5b23afa218ea5643d03a601e6cc4e92e05a838";
const INT_SIG: &str = "30440220017932ae1ad3ea3f928babe10fd015f4500ac55947a7090f144ca89849dd8c6e02201a50bfc906383b0bcccd77f13090915e4dda6286d52775a4c9ba752b87d7a09c";

const ROOT_TBS: &str = "3082013ba003020102021470c8fc108f039963f2821b89856742f2fce61a82300a06082a8648ce3d04030230183116301406035504030c0d447265616d506b6978526f6f74301e170d3236303631393137343931395a170d3336303631363137343931395a30183116301406035504030c0d447265616d506b6978526f6f743059301306072a8648ce3d020106082a8648ce3d03010703420004ae415c1d88ea9a9ad889fda90081db90ceb30b4159804acf222e0ff86778f8bfd5b1a3331df5d0ce030fab39325a0f5efeebb8b94a68fc1deb02f3bce3dfcd57a3633061301d0603551d0e041604147b5b23afa218ea5643d03a601e6cc4e92e05a838301f0603551d230418301680147b5b23afa218ea5643d03a601e6cc4e92e05a838300f0603551d130101ff040530030101ff300e0603551d0f0101ff040403020106";
const ROOT_SIG: &str = "3045022100cefefe5c75cdc00b9c86dd36f1a5f6b82f6ebeb79de2493859f1c9153bf94df602200e731b52226fb509ccc42eca0abfe89df86709de1f48dad07e3a25cf91e086f0";

// SPKI EC points (uncompressed SEC1) -- the `#'ECPoint'{}` each issuer presents.
const ROOT_POINT: &str = "04ae415c1d88ea9a9ad889fda90081db90ceb30b4159804acf222e0ff86778f8bfd5b1a3331df5d0ce030fab39325a0f5efeebb8b94a68fc1deb02f3bce3dfcd57";
const INT_POINT: &str = "04a600d7a9475056ed7412f86ac2f3eed1c295c16cb60b092125a596e8e06c0ceb3fb198c48a68949d68a6ea5eafb627d10a93e9300d9ffa05ee042fba396fbca1";

fn fixture_path() -> String {
    format!(
        "{}/tests/fixtures/pkix_chain.pem",
        env!("CARGO_MANIFEST_DIR")
    )
}

/// DREAM's native `public_key:pem_decode/1` parses the committed chain into
/// three `{'Certificate', Der, not_encrypted}` entries -- the entry shape
/// `pkix_path_validation` callers (`ssl`, `pubkey_cert`) consume.
#[test]
fn pem_decode_chain_yields_three_certificate_entries() {
    let tbl = BifTable::new();
    let pem = std::fs::read(fixture_path()).expect("fixture readable");
    let bif = tbl
        .lookup("public_key", "pem_decode", 1)
        .expect("public_key:pem_decode/1 registered");
    let entries = match tbl.dispatch(bif, &[bin(pem)]) {
        Ok(NativeOutcome::Return(t)) => list_to_vec(&t),
        other => panic!("pem_decode/1 must return a list, got {other:?}"),
    };
    assert_eq!(entries.len(), 3, "chain PEM has root + intermediate + leaf");
    for e in &entries {
        match e.view() {
            ReprView::Tuple(t) if t.len() == 3 => {
                assert!(
                    matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Certificate"),
                    "entry tag must be 'Certificate'"
                );
                assert!(
                    matches!(t[1].view(), ReprView::Binary(_)),
                    "entry DER must be a binary"
                );
                assert!(
                    matches!(t[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted"),
                    "unencrypted cert entry tag"
                );
            }
            other => panic!("each entry must be a 3-tuple, got {other:?}"),
        }
    }
}

/// Each chain link verifies `true` against its real issuer's key -- exactly what
/// `pkix_path_validation` asserts walking root -> intermediate -> leaf.
#[test]
fn each_link_verifies_true_against_its_real_issuer() {
    let tbl = BifTable::new();
    assert_eq!(
        verify_link(&tbl, "sha256", ROOT_TBS, ROOT_SIG, ROOT_POINT),
        Ok(true),
        "root self-signature must verify (chain anchor)"
    );
    assert_eq!(
        verify_link(&tbl, "sha256", INT_TBS, INT_SIG, ROOT_POINT),
        Ok(true),
        "intermediate must verify against the root's key"
    );
    assert_eq!(
        verify_link(&tbl, "sha256", LEAF_TBS, LEAF_SIG, INT_POINT),
        Ok(true),
        "leaf must verify against the intermediate's key"
    );
}

/// The leaf must NOT verify against the *root's* key. `pkix_path_validation`
/// relies on this discrimination to reject a chain whose links do not actually
/// sign one another -- a spurious `true` here would make DREAM accept chains C
/// BEAM rejects (the `{bad_cert, invalid_signature}` / chain-build foundation).
#[test]
fn wrong_issuer_link_verifies_false_not_spurious_true() {
    let tbl = BifTable::new();
    assert_eq!(
        verify_link(&tbl, "sha256", LEAF_TBS, LEAF_SIG, ROOT_POINT),
        Ok(false),
        "leaf signed by intermediate must NOT verify against the root's key"
    );
}

/// A tampered TBS verifies `false` against the correct issuer -- the
/// `{bad_cert, invalid_signature}` path proper. Flipping one TBS byte must flip
/// the result to `false` (fail closed), matching OTP.
#[test]
fn tampered_tbs_verifies_false() {
    let tbl = BifTable::new();
    let mut tbs = hex(LEAF_TBS);
    tbs[0] ^= 0x01;
    let r = verify5(
        &tbl,
        &[
            atom("ecdsa"),
            atom("sha256"),
            bin(tbs),
            bin(hex(LEAF_SIG)),
            list2(bin(hex(INT_POINT)), atom("secp256r1")),
        ],
    );
    assert_eq!(
        r,
        Ok(false),
        "a tampered TBS must fail closed (invalid_signature), got {r:?}"
    );
}
