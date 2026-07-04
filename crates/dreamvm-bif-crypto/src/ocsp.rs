//! OCSP staple validation -- a Rust mirror of OTP's
//! `public_key:pkix_ocsp_validate/5` (`lib/public_key/src/public_key.erl`) and
//! its `pubkey_ocsp` engine (`lib/public_key/src/pubkey_ocsp.erl`).
//!
//! The TLS stapling client (`dreamvm-bif-ssl`) hands us the DER bytes the server
//! stapled in the `status_request` extension, the issuer certificate from the
//! verified chain, and the end-entity certificate.  We decode the
//! `OCSPResponse` -> `BasicOCSPResponse` -> `tbsResponseData` / `SingleResponse`
//! structures (ASN.1 shapes: `lib/public_key/asn1/OCSP-2024-08.asn1`), establish
//! responder trust, verify the responder signature over `tbsResponseData`, check
//! response freshness + the optional nonce, and finally read `certStatus`.
//!
//! The verdict maps onto OTP's observable path-validation outcome:
//!
//! | this module          | OTP `pkix_ocsp_validate/5`                                   | TLS alert (`ssl_handshake:path_validation_alert/3`) |
//! |----------------------|--------------------------------------------------------------|-----------------------------------------------------|
//! | [`OcspVerdict::Good`]         | `{ok, _}`                                            | (accept)                                            |
//! | [`OcspVerdict::Revoked`]      | `{error, {bad_cert, {revoked, _}}}`                  | `certificate_revoked`                               |
//! | [`OcspVerdict::Undetermined`] | `{error, {bad_cert, {revocation_status_undetermined, _}}}` | `bad_certificate`                             |
//!
//! Every ASN.1 shape and verdict here was confirmed against OTP 29 by running
//! `public_key:pkix_ocsp_validate/5` over OpenSSL-minted fixtures (see
//! `tests/fixtures/ocsp/README.md` and `tests/ocsp_validate.rs`).
//!
//! Responder-signature and delegated-responder cert-signature verification reuse
//! `x509-parser`'s `verify` backend (ring) -- the same primitive the rest of the
//! crate leans on -- so no new crypto backend is introduced.  Signature
//! algorithms are therefore limited to what ring exposes (RSA PKCS#1 v1.5
//! SHA-1/256/384/512, RSA-PSS, ECDSA P-256/P-384, Ed25519); an exotic responder
//! signature algorithm outside that set yields [`OcspVerdict::Undetermined`]
//! (a `bad_certificate` alert) rather than a false accept.

use ring::digest;
use x509_parser::asn1_rs::{BitString, FromDer};
use x509_parser::certificate::X509Certificate;
use x509_parser::verify::verify_signature as x509_verify_signature;
use x509_parser::x509::AlgorithmIdentifier;

use crate::pki::{DerErr, DerTlv, der_tlv};

/// The revocation verdict for a present OCSP staple, mirroring the three
/// observable outcomes of OTP's `public_key:pkix_ocsp_validate/5`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcspVerdict {
    /// `certStatus = good` and the response validated -- accept the certificate.
    Good,
    /// `certStatus = revoked` -- OTP's `{bad_cert, {revoked, _}}`
    /// (`certificate_revoked` alert).
    Revoked,
    /// The revocation status could not be determined (unknown status, bad
    /// responder signature, stale response, nonce mismatch, no matching single
    /// response, or a malformed / unsupported response) -- OTP's
    /// `{bad_cert, {revocation_status_undetermined, _}}` (`bad_certificate` alert).
    Undetermined,
}

/// A validation verdict plus a short machine reason (the OTP `Reason` term's
/// spirit), carried for the TLS alert description string.
#[derive(Debug, Clone, Copy)]
pub struct OcspOutcome {
    /// The revocation verdict.
    pub verdict: OcspVerdict,
    /// A short machine-readable reason (e.g. `"revoked"`, `"nonce_mismatch"`),
    /// surfaced in the TLS alert description string.
    pub reason: &'static str,
}

/// Validate a present OCSP staple against the issuer + end-entity certificates.
///
/// - `ocsp_der` -- the stapled `OCSPResponse` DER (never empty; presence is
///   enforced upstream by the TLS `StaplingVerifier`).
/// - `issuer_der` -- DER of the certificate that issued `end_entity_der` (from
///   the verified chain).
/// - `end_entity_der` -- DER of the server's leaf certificate (for CertID match).
/// - `now_unix_secs` -- current wall-clock time (`producedAt` / `thisUpdate` /
///   `nextUpdate` freshness reference).
/// - `nonce_sent` -- the `id-pkix-ocsp-nonce` value the client requested, if any.
///   DREAM's rustls client does not emit an OCSP nonce, so this is `None` on the
///   wired path; the full nonce comparison is exercised by the validator's tests.
///
/// Mirrors OTP's `pkix_ocsp_validate/5` verdict exactly (see module docs).
pub fn validate_staple(
    ocsp_der: &[u8],
    issuer_der: &[u8],
    end_entity_der: &[u8],
    now_unix_secs: u64,
    nonce_sent: Option<&[u8]>,
) -> OcspOutcome {
    match validate_inner(
        ocsp_der,
        issuer_der,
        end_entity_der,
        now_unix_secs,
        nonce_sent,
    ) {
        Ok(Decided::Good) => OcspOutcome {
            verdict: OcspVerdict::Good,
            reason: "good",
        },
        Ok(Decided::Revoked) => OcspOutcome {
            verdict: OcspVerdict::Revoked,
            reason: "revoked",
        },
        Err(reason) => OcspOutcome {
            verdict: OcspVerdict::Undetermined,
            reason,
        },
    }
}

/// Whether `issuer_candidate_der`'s subject DN equals `subject_der`'s issuer DN
/// -- i.e. the candidate is a plausible issuer of the subject certificate.
///
/// The TLS `StaplingVerifier` uses this to recover the issuer certificate from
/// the configured trust anchors when the leaf is presented without an
/// intermediate (leaf signed directly by a root).  Returns `false` if either
/// certificate fails to parse.
pub fn cert_is_issuer_of(issuer_candidate_der: &[u8], subject_der: &[u8]) -> bool {
    let subject = match X509Certificate::from_der(subject_der) {
        Ok((_, c)) => c,
        Err(_) => return false,
    };
    let candidate = match X509Certificate::from_der(issuer_candidate_der) {
        Ok((_, c)) => c,
        Err(_) => return false,
    };
    candidate.subject().as_raw() == subject.issuer().as_raw()
}

/// The two accept/revoke outcomes; everything else is an `Err(reason)` folded to
/// [`OcspVerdict::Undetermined`].
enum Decided {
    Good,
    Revoked,
}

/// The full validation pipeline, mirroring `pubkey_ocsp:verify_response/5` then
/// `find_single_response/3` then `status/2`.
fn validate_inner(
    ocsp_der: &[u8],
    issuer_der: &[u8],
    end_entity_der: &[u8],
    now: u64,
    nonce_sent: Option<&[u8]>,
) -> Result<Decided, &'static str> {
    let basic_der = parse_ocsp_response(ocsp_der)?;
    let basic = parse_basic(basic_der)?;

    // pubkey_ocsp:verify_response/5, in order:
    // 1. verify_past_timestamp(producedAt)
    if basic.produced_at > now {
        return Err("ocsp_stale_response");
    }
    // 2. verify_signature: responder trust + signature over tbsResponseData.
    if !responder_signature_ok(&basic, issuer_der) {
        return Err("ocsp_responder_cert_not_found");
    }
    // 3. verify_nonce (RFC 8954 3.1 / RFC 6960 4.4): a requested-but-absent nonce
    //    does NOT stop processing; only a present-and-mismatched nonce fails.
    match (nonce_sent, basic.nonce_ext) {
        (None, _) | (Some(_), None) => {}
        (Some(sent), Some(received)) => {
            if sent != received {
                return Err("nonce_mismatch");
            }
        }
    }

    // pubkey_ocsp:find_single_response/3 + status/2.
    match find_single_response(&basic, issuer_der, end_entity_der, now)? {
        CertStatus::Good => Ok(Decided::Good),
        CertStatus::Revoked => Ok(Decided::Revoked),
        CertStatus::Unknown => Err("cert_status_unknown"),
    }
}

// ---------------------------------------------------------------------------
// DER walking helpers (built on crate::pki's proven TLV reader)
// ---------------------------------------------------------------------------

const TAG_BOOLEAN: u8 = 0x01;
const TAG_INTEGER: u8 = 0x02;
const TAG_BIT_STRING: u8 = 0x03;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_OID: u8 = 0x06;
const TAG_ENUMERATED: u8 = 0x0a;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_CTX0: u8 = 0xa0; // [0] EXPLICIT / constructed
const TAG_CTX1: u8 = 0xa1; // [1] EXPLICIT / constructed
const TAG_CTX2: u8 = 0xa2; // [2] EXPLICIT / constructed
// CertStatus CHOICE (IMPLICIT tags): good [0] NULL, revoked [1] RevokedInfo,
// unknown [2] NULL.
const TAG_STATUS_GOOD: u8 = 0x80; // [0] IMPLICIT NULL (primitive)
const TAG_STATUS_REVOKED: u8 = 0xa1; // [1] IMPLICIT SEQUENCE (constructed)
const TAG_STATUS_UNKNOWN: u8 = 0x82; // [2] IMPLICIT NULL (primitive)

// Raw OID content bytes (no tag/length).
const OID_OCSP_BASIC: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01, 0x01];
const OID_OCSP_NONCE: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01, 0x02];
const OID_SHA1: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];
const OID_SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
const OID_SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
const OID_SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];

/// A sequential reader over the content bytes of a DER SEQUENCE (or any
/// constructed TLV), yielding one TLV at a time.
struct Seq<'a>(&'a [u8]);

impl<'a> Seq<'a> {
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }
    /// Take the next TLV, advancing past it.
    fn take(&mut self) -> Result<DerTlv<'a>, DerErr> {
        let buf: &'a [u8] = self.0;
        let tlv = der_tlv(buf)?;
        self.0 = &buf[tlv.total..];
        Ok(tlv)
    }
    /// Take the next TLV and also return its raw (header+content) bytes, for
    /// the fields whose exact encoding is signed / hashed.
    fn take_raw(&mut self) -> Result<(DerTlv<'a>, &'a [u8]), DerErr> {
        let buf: &'a [u8] = self.0;
        let tlv = der_tlv(buf)?;
        let raw = &buf[..tlv.total];
        self.0 = &buf[tlv.total..];
        Ok((tlv, raw))
    }
    /// Take the next TLV, requiring a specific tag.
    fn take_tag(&mut self, tag: u8) -> Result<DerTlv<'a>, DerErr> {
        let tlv = self.take()?;
        if tlv.tag != tag {
            return Err(DerErr);
        }
        Ok(tlv)
    }
}

fn malformed<T>(r: Result<T, DerErr>) -> Result<T, &'static str> {
    r.map_err(|_| "malformed_ocsp_response")
}

// ---------------------------------------------------------------------------
// OCSPResponse / BasicOCSPResponse
// ---------------------------------------------------------------------------

/// Decode `OCSPResponse` -> the DER of the inner `BasicOCSPResponse`.
///
/// ```asn1
/// OCSPResponse ::= SEQUENCE { responseStatus OCSPResponseStatus,
///                             responseBytes [0] EXPLICIT ResponseBytes OPTIONAL }
/// ResponseBytes ::= SEQUENCE { responseType OBJECT IDENTIFIER,
///                              response OCTET STRING }
/// ```
///
/// OTP: `pubkey_ocsp:decode_response/1` + `decode_response_bytes/1`.
fn parse_ocsp_response(der: &[u8]) -> Result<&[u8], &'static str> {
    let outer = malformed(der_tlv(der))?;
    if outer.tag != TAG_SEQUENCE {
        return Err("malformed_ocsp_response");
    }
    let mut s = Seq(outer.content);
    let status = malformed(s.take_tag(TAG_ENUMERATED))?;
    // OCSPResponseStatus successful(0); any other value is a hard failure.
    if status.content != [0x00] {
        return Err("ocsp_response_status_not_successful");
    }
    let response_bytes = malformed(s.take_tag(TAG_CTX0))?; // [0] EXPLICIT
    let rb_seq = malformed(der_tlv(response_bytes.content))?;
    if rb_seq.tag != TAG_SEQUENCE {
        return Err("malformed_ocsp_response");
    }
    let mut rb = Seq(rb_seq.content);
    let response_type = malformed(rb.take_tag(TAG_OID))?;
    if response_type.content != OID_OCSP_BASIC {
        return Err("ocsp_response_type_not_supported");
    }
    let response = malformed(rb.take_tag(TAG_OCTET_STRING))?;
    Ok(response.content)
}

/// A decoded `BasicOCSPResponse` with the raw slices needed for signature
/// verification kept intact.
struct Basic<'a> {
    /// The raw `tbsResponseData` TLV bytes -- exactly what the responder signed.
    tbs_raw: &'a [u8],
    /// Raw `signatureAlgorithm` `AlgorithmIdentifier` TLV.
    sig_alg_der: &'a [u8],
    /// Raw `signature` BIT STRING TLV.
    sig_der: &'a [u8],
    /// Embedded responder certificate DERs (the `certs [0]` field), in order.
    certs: Vec<&'a [u8]>,
    /// `ResponderID` (byName / byKey).
    responder: ResponderId<'a>,
    /// `producedAt`, as unix seconds.
    produced_at: u64,
    /// `responses` (`SEQUENCE OF SingleResponse`).
    responses: Vec<SingleResponse<'a>>,
    /// The `id-pkix-ocsp-nonce` response-extension `extnValue` content, verbatim
    /// (OTP compares the nonce byte-for-byte against this wrapped OCTET STRING).
    nonce_ext: Option<&'a [u8]>,
}

/// ```asn1
/// BasicOCSPResponse ::= SEQUENCE { tbsResponseData ResponseData,
///                                  signatureAlgorithm AlgorithmIdentifier,
///                                  signature BIT STRING,
///                                  certs [0] EXPLICIT SEQUENCE OF Certificate OPTIONAL }
/// ```
fn parse_basic(der: &[u8]) -> Result<Basic<'_>, &'static str> {
    let outer = malformed(der_tlv(der))?;
    if outer.tag != TAG_SEQUENCE {
        return Err("malformed_ocsp_response");
    }
    let mut s = Seq(outer.content);

    let (tbs_tlv, tbs_raw) = malformed(s.take_raw())?;
    if tbs_tlv.tag != TAG_SEQUENCE {
        return Err("malformed_ocsp_response");
    }
    let (_sig_alg_tlv, sig_alg_der) = malformed(s.take_raw())?;
    let (sig_tlv, sig_der) = malformed(s.take_raw())?;
    if sig_tlv.tag != TAG_BIT_STRING {
        return Err("malformed_ocsp_response");
    }

    let mut certs = Vec::new();
    if s.peek() == Some(TAG_CTX0) {
        let certs_wrapper = malformed(s.take_tag(TAG_CTX0))?; // [0] EXPLICIT
        let certs_seq = malformed(der_tlv(certs_wrapper.content))?;
        if certs_seq.tag != TAG_SEQUENCE {
            return Err("malformed_ocsp_response");
        }
        let mut cs = Seq(certs_seq.content);
        while !cs.is_empty() {
            let (_, cert_raw) = malformed(cs.take_raw())?;
            certs.push(cert_raw);
        }
    }

    let ResponseData {
        responder,
        produced_at,
        responses,
        nonce_ext,
    } = parse_response_data(tbs_tlv.content)?;

    Ok(Basic {
        tbs_raw,
        sig_alg_der,
        sig_der,
        certs,
        responder,
        produced_at,
        responses,
        nonce_ext,
    })
}

enum ResponderId<'a> {
    /// The DER of the responder's `Name` (rdnSequence SEQUENCE).
    ByName(&'a [u8]),
    /// The SHA-1 hash of the responder's public key.
    ByKey(&'a [u8]),
}

struct ResponseData<'a> {
    responder: ResponderId<'a>,
    produced_at: u64,
    responses: Vec<SingleResponse<'a>>,
    nonce_ext: Option<&'a [u8]>,
}

/// ```asn1
/// ResponseData ::= SEQUENCE { version [0] EXPLICIT Version DEFAULT v1,
///                             responderID ResponderID,
///                             producedAt GeneralizedTime,
///                             responses SEQUENCE OF SingleResponse,
///                             responseExtensions [1] EXPLICIT Extensions OPTIONAL }
/// ResponderID ::= CHOICE { byName [1] Name, byKey [2] KeyHash }  -- EXPLICIT tags
/// ```
fn parse_response_data(content: &[u8]) -> Result<ResponseData<'_>, &'static str> {
    let mut s = Seq(content);

    // version [0] EXPLICIT DEFAULT v1 -- present only when non-default; skip.
    if s.peek() == Some(TAG_CTX0) {
        malformed(s.take())?;
    }

    let rid = malformed(s.take())?;
    let responder = match rid.tag {
        TAG_CTX1 => {
            // byName [1] EXPLICIT Name -> the inner Name SEQUENCE, raw.
            let name = malformed(der_tlv(rid.content))?;
            if name.tag != TAG_SEQUENCE {
                return Err("malformed_ocsp_response");
            }
            ResponderId::ByName(&rid.content[..name.total])
        }
        TAG_CTX2 => {
            // byKey [2] EXPLICIT KeyHash (OCTET STRING).
            let kh = malformed(der_tlv(rid.content))?;
            if kh.tag != TAG_OCTET_STRING {
                return Err("malformed_ocsp_response");
            }
            ResponderId::ByKey(kh.content)
        }
        _ => return Err("malformed_ocsp_response"),
    };

    let produced_at = generalized_time(malformed(s.take_tag(TAG_GENERALIZED_TIME))?.content)?;

    let responses_tlv = malformed(s.take_tag(TAG_SEQUENCE))?;
    let mut responses = Vec::new();
    let mut rs = Seq(responses_tlv.content);
    while !rs.is_empty() {
        let sr = malformed(rs.take_tag(TAG_SEQUENCE))?;
        responses.push(parse_single_response(sr.content)?);
    }

    // responseExtensions [1] EXPLICIT Extensions OPTIONAL -> nonce, if present.
    let mut nonce_ext = None;
    if s.peek() == Some(TAG_CTX1) {
        let exts_wrapper = malformed(s.take_tag(TAG_CTX1))?;
        let exts_seq = malformed(der_tlv(exts_wrapper.content))?;
        if exts_seq.tag == TAG_SEQUENCE {
            nonce_ext = find_nonce_extn(exts_seq.content)?;
        }
    }

    Ok(ResponseData {
        responder,
        produced_at,
        responses,
        nonce_ext,
    })
}

#[derive(Clone, Copy)]
enum CertStatus {
    Good,
    Revoked,
    Unknown,
}

struct SingleResponse<'a> {
    hash_oid: &'a [u8],
    issuer_name_hash: &'a [u8],
    issuer_key_hash: &'a [u8],
    serial: &'a [u8],
    status: CertStatus,
    this_update: u64,
    next_update: Option<u64>,
}

/// ```asn1
/// SingleResponse ::= SEQUENCE { certID CertID, certStatus CertStatus,
///                               thisUpdate GeneralizedTime,
///                               nextUpdate [0] EXPLICIT GeneralizedTime OPTIONAL,
///                               singleExtensions [1] EXPLICIT Extensions OPTIONAL }
/// CertID ::= SEQUENCE { hashAlgorithm AlgorithmIdentifier,
///                       issuerNameHash OCTET STRING, issuerKeyHash OCTET STRING,
///                       serialNumber CertificateSerialNumber }
/// ```
fn parse_single_response(content: &[u8]) -> Result<SingleResponse<'_>, &'static str> {
    let mut s = Seq(content);

    let cert_id = malformed(s.take_tag(TAG_SEQUENCE))?;
    let (hash_oid, issuer_name_hash, issuer_key_hash, serial) = {
        let mut c = Seq(cert_id.content);
        let hash_alg = malformed(c.take_tag(TAG_SEQUENCE))?;
        let oid = malformed(der_tlv(hash_alg.content))?;
        if oid.tag != TAG_OID {
            return Err("malformed_ocsp_response");
        }
        let name_hash = malformed(c.take_tag(TAG_OCTET_STRING))?;
        let key_hash = malformed(c.take_tag(TAG_OCTET_STRING))?;
        let serial = malformed(c.take_tag(TAG_INTEGER))?;
        (
            oid.content,
            name_hash.content,
            key_hash.content,
            serial.content,
        )
    };

    let status_tlv = malformed(s.take())?;
    let status = match status_tlv.tag {
        TAG_STATUS_GOOD => CertStatus::Good,
        TAG_STATUS_REVOKED => CertStatus::Revoked,
        TAG_STATUS_UNKNOWN => CertStatus::Unknown,
        _ => return Err("malformed_ocsp_response"),
    };

    let this_update = generalized_time(malformed(s.take_tag(TAG_GENERALIZED_TIME))?.content)?;

    let mut next_update = None;
    if s.peek() == Some(TAG_CTX0) {
        let nu_wrapper = malformed(s.take_tag(TAG_CTX0))?;
        let nu = malformed(der_tlv(nu_wrapper.content))?;
        if nu.tag != TAG_GENERALIZED_TIME {
            return Err("malformed_ocsp_response");
        }
        next_update = Some(generalized_time(nu.content)?);
    }
    // singleExtensions [1] EXPLICIT -> ignored (no revocation-relevant field used).

    Ok(SingleResponse {
        hash_oid,
        issuer_name_hash,
        issuer_key_hash,
        serial,
        status,
        this_update,
        next_update,
    })
}

/// Find the `id-pkix-ocsp-nonce` extension's `extnValue` content bytes, if any.
///
/// ```asn1
/// Extension ::= SEQUENCE { extnID OBJECT IDENTIFIER,
///                          critical BOOLEAN DEFAULT FALSE,
///                          extnValue OCTET STRING }
/// ```
///
/// OTP's `get_nonce_value/1` returns this `extnValue` verbatim (the wrapped
/// `OCTET STRING`), and `verify_nonce/2` compares it byte-for-byte against the
/// requested nonce.
fn find_nonce_extn(seq_content: &[u8]) -> Result<Option<&[u8]>, &'static str> {
    let mut s = Seq(seq_content);
    while !s.is_empty() {
        let ext = malformed(s.take_tag(TAG_SEQUENCE))?;
        let mut e = Seq(ext.content);
        let oid = malformed(e.take_tag(TAG_OID))?;
        // optional critical BOOLEAN
        if e.peek() == Some(TAG_BOOLEAN) {
            malformed(e.take())?;
        }
        let extn_value = malformed(e.take_tag(TAG_OCTET_STRING))?;
        if oid.content == OID_OCSP_NONCE {
            return Ok(Some(extn_value.content));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Responder trust + signature (pubkey_ocsp:verify_signature/7)
// ---------------------------------------------------------------------------

/// Establish responder trust and verify the signature over `tbsResponseData`,
/// mirroring `pubkey_ocsp:verify_signature/7` over the candidate list
/// `embedded certs ++ [issuer]`.
///
/// A candidate must (a) match the `ResponderID`, (b) be an authorized responder
/// (issuer-signed directly, or an issuer-delegated `id-kp-OCSPSigning` cert), and
/// (c) have a public key that verifies the response signature.  The first
/// candidate meeting all three wins; none -> `false`
/// (`ocsp_responder_cert_not_found`).
fn responder_signature_ok(basic: &Basic<'_>, issuer_der: &[u8]) -> bool {
    let issuer = match X509Certificate::from_der(issuer_der) {
        Ok((_, c)) => c,
        Err(_) => return false,
    };
    let sig_alg = match AlgorithmIdentifier::from_der(basic.sig_alg_der) {
        Ok((_, a)) => a,
        Err(_) => return false,
    };
    let sig_value = match BitString::from_der(basic.sig_der) {
        Ok((_, b)) => b,
        Err(_) => return false,
    };

    // certs [0] first, then the issuer (matching OTP's `... ++ [IssuerCert]`).
    let candidates = basic
        .certs
        .iter()
        .copied()
        .chain(std::iter::once(issuer_der));

    for cand_der in candidates {
        let cand = match X509Certificate::from_der(cand_der) {
            Ok((_, c)) => c,
            Err(_) => continue,
        };
        if !is_responder(&basic.responder, &cand) {
            continue;
        }
        if !is_authorized_responder(cand_der, &cand, issuer_der, &issuer) {
            continue;
        }
        if x509_verify_signature(cand.public_key(), &sig_alg, &sig_value, basic.tbs_raw).is_ok() {
            return true;
        }
    }
    false
}

/// `pubkey_ocsp:is_responder_cert/2`: match the `ResponderID` against a candidate.
fn is_responder(responder: &ResponderId<'_>, cand: &X509Certificate<'_>) -> bool {
    match responder {
        ResponderId::ByName(name_der) => *name_der == cand.subject().as_raw(),
        ResponderId::ByKey(key_hash) => {
            let spki_key = cand.public_key().subject_public_key.data.as_ref();
            digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, spki_key).as_ref() == *key_hash
        }
    }
}

/// `pubkey_ocsp:is_authorized_responder/3` (Case1 issuer-signed, Case2
/// issuer-delegated `id-kp-OCSPSigning`).  Case3 (a caller-trusted responder) is
/// not offered here -- matching `pkix_ocsp_validate/5` invoked without an
/// `is_trusted_responder_fun`, whose default is `fun(_) -> false`.
fn is_authorized_responder(
    cand_der: &[u8],
    cand: &X509Certificate<'_>,
    issuer_der: &[u8],
    issuer: &X509Certificate<'_>,
) -> bool {
    // Case1: the issuing CA signed the response directly (record equality; DER is
    // canonical so a byte-equal cert decodes to an equal record).
    if cand_der == issuer_der {
        return true;
    }
    // Case2: a CA-designated responder -- issued by the CA (pkix_is_issuer),
    // carrying id-kp-OCSPSigning, and whose own signature verifies under the CA.
    let issued_by_ca = cand.issuer().as_raw() == issuer.subject().as_raw();
    issued_by_ca
        && has_ocsp_signing_eku(cand)
        && cand.verify_signature(Some(issuer.public_key())).is_ok()
}

/// `pubkey_ocsp:designated_for_ocsp_signing/1`: the candidate's extendedKeyUsage
/// carries `id-kp-OCSPSigning`.
fn has_ocsp_signing_eku(cand: &X509Certificate<'_>) -> bool {
    matches!(cand.extended_key_usage(), Ok(Some(eku)) if eku.value.ocsp_signing)
}

// ---------------------------------------------------------------------------
// find_single_response / status
// ---------------------------------------------------------------------------

/// `pubkey_ocsp:find_single_response/3` + `match_single_response/4`: pick the
/// `SingleResponse` whose CertID matches (issuer name+key hash, serial) the
/// end-entity under this issuer, and whose `thisUpdate`/`nextUpdate` are fresh.
fn find_single_response(
    basic: &Basic<'_>,
    issuer_der: &[u8],
    end_entity_der: &[u8],
    now: u64,
) -> Result<CertStatus, &'static str> {
    let issuer = malformed_x509(X509Certificate::from_der(issuer_der))?;
    let leaf = malformed_x509(X509Certificate::from_der(end_entity_der))?;

    let issuer_name_der = issuer.subject().as_raw();
    let issuer_key = issuer.public_key().subject_public_key.data.as_ref();
    let leaf_serial = trim_leading_zeros(leaf.raw_serial());

    for sr in &basic.responses {
        let Some(hash) = hash_alg(sr.hash_oid) else {
            continue;
        };
        if trim_leading_zeros(sr.serial) != leaf_serial {
            continue;
        }
        if digest::digest(hash, issuer_name_der).as_ref() != sr.issuer_name_hash {
            continue;
        }
        if digest::digest(hash, issuer_key).as_ref() != sr.issuer_key_hash {
            continue;
        }
        // thisUpdate must be in the past; nextUpdate (if present) in the future.
        if sr.this_update > now {
            continue;
        }
        if let Some(next) = sr.next_update
            && next < now
        {
            continue;
        }
        return Ok(sr.status);
    }
    Err("no_matched_response")
}

fn malformed_x509<'a>(
    r: Result<
        (&'a [u8], X509Certificate<'a>),
        x509_parser::nom::Err<x509_parser::error::X509Error>,
    >,
) -> Result<X509Certificate<'a>, &'static str> {
    r.map(|(_, c)| c).map_err(|_| "malformed_ocsp_response")
}

/// Map a CertID `hashAlgorithm` OID to the ring digest algorithm, or `None` for
/// an unsupported hash.
fn hash_alg(oid: &[u8]) -> Option<&'static digest::Algorithm> {
    match oid {
        OID_SHA1 => Some(&digest::SHA1_FOR_LEGACY_USE_ONLY),
        OID_SHA256 => Some(&digest::SHA256),
        OID_SHA384 => Some(&digest::SHA384),
        OID_SHA512 => Some(&digest::SHA512),
        _ => None,
    }
}

/// Compare serial numbers as magnitudes -- a DER INTEGER may carry a leading
/// `0x00` to keep it positive; strip it on both sides before comparing.
fn trim_leading_zeros(mut b: &[u8]) -> &[u8] {
    while b.len() > 1 && b[0] == 0 {
        b = &b[1..];
    }
    b
}

/// Parse an ASN.1 `GeneralizedTime` (`YYYYMMDDHHMMSSZ`, the profile OCSP uses) to
/// unix seconds.  Fractional seconds and non-`Z` zones are not emitted by OTP /
/// OpenSSL OCSP responders and are rejected as malformed.
fn generalized_time(bytes: &[u8]) -> Result<u64, &'static str> {
    if bytes.len() != 15 || bytes[14] != b'Z' {
        return Err("malformed_ocsp_response");
    }
    let d = |i: usize| -> Result<i64, &'static str> {
        let c = bytes[i];
        if c.is_ascii_digit() {
            Ok((c - b'0') as i64)
        } else {
            Err("malformed_ocsp_response")
        }
    };
    let num = |a: usize, n: usize| -> Result<i64, &'static str> {
        let mut v = 0i64;
        for i in a..a + n {
            v = v * 10 + d(i)?;
        }
        Ok(v)
    };
    let year = num(0, 4)?;
    let month = num(4, 2)?;
    let day = num(6, 2)?;
    let hour = num(8, 2)?;
    let min = num(10, 2)?;
    let sec = num(12, 2)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return Err("malformed_ocsp_response");
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + hour * 3_600 + min * 60 + sec;
    u64::try_from(secs).map_err(|_| "malformed_ocsp_response")
}

/// Days since the unix epoch (1970-01-01) for a proleptic-Gregorian date.
/// Howard Hinnant's `days_from_civil` (public domain).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generalized_time_parses_epoch_and_a_known_instant() {
        // 1970-01-01T00:00:00Z -> 0.
        assert_eq!(generalized_time(b"19700101000000Z"), Ok(0));
        // 2026-01-01T00:00:00Z -- cross-checked against `date -u -d ... +%s`.
        assert_eq!(generalized_time(b"20260101000000Z"), Ok(1_767_225_600));
        // 2000-02-29 (leap day) T12:00:00Z.
        assert_eq!(generalized_time(b"20000229120000Z"), Ok(951_825_600));
    }

    #[test]
    fn generalized_time_rejects_malformed() {
        assert!(generalized_time(b"20260101000000").is_err()); // no Z
        assert!(generalized_time(b"2026010100000Z").is_err()); // too short
        assert!(generalized_time(b"20261301000000Z").is_err()); // month 13
        assert!(generalized_time(b"2026010100xx00Z").is_err()); // non-digit
    }

    #[test]
    fn trim_leading_zeros_compares_serial_magnitudes() {
        assert_eq!(trim_leading_zeros(&[0x00, 0x80, 0x01]), &[0x80, 0x01]);
        assert_eq!(trim_leading_zeros(&[0x00]), &[0x00]); // never empties
        assert_eq!(trim_leading_zeros(&[0x12, 0x34]), &[0x12, 0x34]);
    }

    #[test]
    fn known_oids_match_encodings() {
        // Spot-check the OID content bytes against their arc encodings.
        assert_eq!(OID_OCSP_BASIC.last(), Some(&0x01)); // id-pkix-ocsp 1
        assert_eq!(OID_OCSP_NONCE.last(), Some(&0x02)); // id-pkix-ocsp 2
        assert_eq!(OID_SHA256[0], 0x60); // 2.16.840... -> 0x60 first byte
    }
}
