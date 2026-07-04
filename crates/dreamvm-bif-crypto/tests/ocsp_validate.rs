//! OCSP staple validation, differential-tested against OTP 29.
//!
//! Every verdict asserted here was produced by running OTP 29's
//! `public_key:pkix_ocsp_validate/5` over the exact same DER fixtures (see
//! `tests/fixtures/ocsp/README.md`). The fixtures are hermetic: an OpenSSL-minted
//! test CA, a `CN=localhost` leaf, and `openssl ocsp`-signed good / revoked /
//! unknown / no-embedded-certs / nonce responses.
//!
//! OTP 29 gold (all via `pkix_ocsp_validate/5`, no `is_trusted_responder_fun`):
//!
//! ```text
//! resp_good.der          -> {ok, []}                                            => Good
//! resp_good_nocerts.der  -> {ok, []}                                            => Good
//! resp_revoked.der       -> {error,{bad_cert,{revoked,_}}}                      => Revoked
//! resp_unknown.der       -> {error,{bad_cert,{revocation_status_undetermined,'NULL'}}}    => Undetermined
//! resp_good_nonce.der + matching nonce   -> {ok, []}                            => Good
//! resp_good_nonce.der + mismatched nonce -> {error,...,nonce_mismatch}          => Undetermined
//! resp_good.der + requested-but-absent nonce -> {ok,[{missing,ocsp_nonce}]}     => Good
//! ```

use dreamvm_bif_crypto::ocsp::{OcspVerdict, validate_staple};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/ocsp");

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{DIR}/{name}")).unwrap_or_else(|e| panic!("read {name}: {e}"))
}

fn ca() -> Vec<u8> {
    fixture("ca.der")
}
fn leaf() -> Vec<u8> {
    fixture("leaf.der")
}

/// A time firmly inside every fixture's validity window: 2026-07-04T12:00:00Z.
/// The responses' `thisUpdate`/`producedAt` are 2026-07-04 ~06:41Z (past), and
/// they carry no `nextUpdate`, so this instant is always fresh.
const NOW: u64 = 1_783_166_400;

fn verdict(resp: &str, nonce: Option<&[u8]>) -> OcspVerdict {
    validate_staple(&fixture(resp), &ca(), &leaf(), NOW, nonce).verdict
}

/// OTP: `{ok, []}` -- a good, issuer-signed staple (CA cert embedded) is accepted.
#[test]
fn good_staple_accepts() {
    assert_eq!(verdict("resp_good.der", None), OcspVerdict::Good);
}

/// OTP: `{ok, []}` -- a good staple with NO embedded certs still verifies via the
/// appended issuer (`... ++ [IssuerCert]` in `pkix_ocsp_validate/5`).
#[test]
fn good_staple_without_embedded_certs_accepts() {
    assert_eq!(verdict("resp_good_nocerts.der", None), OcspVerdict::Good);
}

/// OTP: `{error,{bad_cert,{revoked,_}}}` -- a revoked cert hard-fails (the TLS
/// layer maps this to a `certificate_revoked` alert).
#[test]
fn revoked_staple_rejects() {
    let out = validate_staple(&fixture("resp_revoked.der"), &ca(), &leaf(), NOW, None);
    assert_eq!(out.verdict, OcspVerdict::Revoked);
    assert_eq!(out.reason, "revoked");
}

/// OTP: `{error,{bad_cert,{revocation_status_undetermined,'NULL'}}}` -- an
/// `unknown` status is undetermined (`bad_certificate` alert).
#[test]
fn unknown_staple_is_undetermined() {
    let out = validate_staple(&fixture("resp_unknown.der"), &ca(), &leaf(), NOW, None);
    assert_eq!(out.verdict, OcspVerdict::Undetermined);
    assert_eq!(out.reason, "cert_status_unknown");
}

/// OTP: `{ok, []}` -- a requested nonce that MATCHES the response nonce accepts.
/// The requested nonce is the response `extnValue` verbatim (the wrapped OCTET
/// STRING `04 10 ...`), matching OTP's byte-for-byte comparison.
#[test]
fn matching_nonce_accepts() {
    let nonce: &[u8] = &[
        0x04, 0x10, 0x11, 0xCD, 0x9B, 0x36, 0x7C, 0x33, 0x2B, 0x6A, 0x27, 0xF2, 0xB4, 0x4E, 0x19,
        0xF5, 0xB0, 0xAD,
    ];
    assert_eq!(
        verdict("resp_good_nonce.der", Some(nonce)),
        OcspVerdict::Good
    );
}

/// OTP: `{error,...,nonce_mismatch}` -- a requested nonce that DIFFERS from the
/// response nonce is undetermined.
#[test]
fn mismatched_nonce_is_undetermined() {
    let out = validate_staple(
        &fixture("resp_good_nonce.der"),
        &ca(),
        &leaf(),
        NOW,
        Some(&[1, 2, 3]),
    );
    assert_eq!(out.verdict, OcspVerdict::Undetermined);
    assert_eq!(out.reason, "nonce_mismatch");
}

/// OTP: `{ok,[{missing,ocsp_nonce}]}` -- requesting a nonce the response omits
/// does NOT stop processing (RFC 8954 3.1 / RFC 6960 4.4); the good status wins.
#[test]
fn requested_but_absent_nonce_still_accepts() {
    assert_eq!(
        verdict("resp_good.der", Some(&[4, 4, 4, 4])),
        OcspVerdict::Good
    );
}

/// A response whose `producedAt` is in the future relative to `now` is a stale /
/// not-yet-valid response -- undetermined (OTP `verify_past_timestamp`).
#[test]
fn future_produced_at_is_undetermined() {
    // Evaluate the good response as if "now" were before it was produced.
    let out = validate_staple(&fixture("resp_good.der"), &ca(), &leaf(), 1, None);
    assert_eq!(out.verdict, OcspVerdict::Undetermined);
    assert_eq!(out.reason, "ocsp_stale_response");
}

/// A CertID that does not match the presented leaf (wrong end-entity) yields no
/// matching single response -- undetermined (OTP `no_matched_response`). Here we
/// pass the CA as the "end entity", whose serial is not the one in the response.
#[test]
fn wrong_end_entity_is_undetermined() {
    let out = validate_staple(&fixture("resp_good.der"), &ca(), &ca(), NOW, None);
    assert_eq!(out.verdict, OcspVerdict::Undetermined);
    assert_eq!(out.reason, "no_matched_response");
}

/// A tampered responder signature fails verification for every candidate,
/// exhausting the list -- undetermined (OTP `ocsp_responder_cert_not_found`).
#[test]
fn tampered_signature_is_undetermined() {
    // The good response, no embedded certs (so only the issuer is a candidate),
    // with one bit flipped inside the signature BIT STRING.
    let mut resp = fixture("resp_good_nocerts.der");
    // The signature is the last structure; flipping a byte near the end lands in
    // the BIT STRING value. Flip the penultimate byte to stay inside it.
    let n = resp.len();
    resp[n - 2] ^= 0xFF;
    let out = validate_staple(&resp, &ca(), &leaf(), NOW, None);
    assert_eq!(out.verdict, OcspVerdict::Undetermined);
    assert_eq!(out.reason, "ocsp_responder_cert_not_found");
}

/// Garbage / truncated DER never panics and is undetermined (malformed).
#[test]
fn malformed_response_is_undetermined_not_panic() {
    for bad in [&b""[..], &b"not der"[..], &[0x30, 0x82, 0xFF, 0xFF][..]] {
        let out = validate_staple(bad, &ca(), &leaf(), NOW, None);
        assert_eq!(out.verdict, OcspVerdict::Undetermined, "bad input {bad:?}");
    }
}
