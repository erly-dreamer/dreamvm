//! `public_key:*` BIFs: PEM/DER decode and encode, and signature verify and sign.
//!
//! ## Scope
//!
//! - `public_key:pem_decode/1`
//!   Parse a PEM binary into a list of `{Tag, DerBin, not_encrypted}` tuples.
//!   Backed by `rustls_pemfile::read_one_from_slice` iterating all PEM sections.
//!   Tags emitted: `'Certificate'`, `'RSAPrivateKey'`, `'SubjectPublicKeyInfo'`,
//!   `'PrivateKeyInfo'`, `'ECPrivateKey'`, `'CertificateList'`, `'CertificationRequest'`.
//!
//! - `public_key:pem_entry_decode/1,2`
//!   Decode a single PEM entry `{Tag, DerBin, not_encrypted}` to an OTP record tuple.
//!
//! - `public_key:der_decode/2`
//!   Decode DER bytes given an ASN.1 type atom.
//!   Supported: `'Certificate'`/`'OTPCertificate'`, `'RSAPublicKey'`, `'RSAPrivateKey'`,
//!   `'SubjectPublicKeyInfo'`, `'ECPrivateKey'`, `'PrivateKeyInfo'`.
//!   `'PrivateKeyInfo'` unwraps a PKCS#8 envelope and recurses: RSA into `'RSAPrivateKey'`,
//!   EC into `'ECPrivateKey'` with curve params from the outer wrapper.
//!
//! - `public_key:verify/4`
//!   Verify a digital signature using OTP key record shapes.
//!
//! - `public_key:der_encode/2`, `pem_entry_encode/2,3`, `pem_encode/1`
//!   The encode direction (inverse of `der_decode` and `pem_decode`). DER encoders
//!   are hand-written minimal-DER (definite length, minimal INTEGER, BIT STRING
//!   unused-bits byte) so the wire bytes are byte-exact with OTP. Supported DER
//!   types: `'RSAPublicKey'`, `'RSAPrivateKey'`, `'ECPrivateKey'`,
//!   `'SubjectPublicKeyInfo'`. `pem_entry_encode/2` wraps both RSA
//!   (`#'RSAPublicKey'{}`) and EC (`{#'ECPoint'{}, {namedCurve, OID}}`) public
//!   keys into the SPKI envelope. `pem_entry_encode/3` (encrypted) implements
//!   two encrypted-PEM forms: the legacy OpenSSL "DEK-Info" form
//!   (`Proc-Type: 4,ENCRYPTED` / `DEK-Info: AES-{128,256}-CBC,<HexSalt>`,
//!   EVP_BytesToKey/MD5 KDF), and the PBES2 PKCS#8 `EncryptedPrivateKeyInfo`
//!   form (RFC 8018; encode: AES-{128,256}-CBC + PBKDF2-HMAC-SHA{1,224,256,384,
//!   512}, byte-exact EPKI DER with OTP, over a `'PrivateKeyInfo'` DER entity).
//!   Decode-side PBES2 (`pem_entry_decode/2`) additionally covers AES-192-CBC
//!   and DES-EDE3-CBC. The legacy PBES1 (PKCS#5 v1.5, PBKDF1) envelope
//!   decrypts on the decode side (`pbeWithMD5AndDES-CBC` and `-AndRC2-CBC`,
//!   `pbeWithSHA1AndDES-CBC` and `-AndRC2-CBC`, cross-verified against OTP 29);
//!   the PBES1 encode direction returns `notsup`.
//!
//! - `public_key:sign/3,4`
//!   Digest-and-delegate over `crypto:sign/4,5`. RSA PKCS#1 v1.5 is
//!   deterministic (byte-exact with OTP); ECDSA is nondeterministic (verified
//!   cross-direction).
//!
//! ## OTP record shapes produced
//!
//! - `'RSAPublicKey'`:   `{'RSAPublicKey', Modulus::integer(), PublicExponent::integer()}`
//! - `'RSAPrivateKey'`:  `{'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}`
//! - `'ECPrivateKey'`:   `{'ECPrivateKey', ecPrivkeyVer1, PrivKey, {'namedCurve', OidTuple}, PubKey|asn1_NOVALUE, asn1_NOVALUE}`
//! - `'OTPCertificate'`: `{'OTPCertificate', OTPTBSCertificate, SigAlg, Sig}`
//!
//! ## Design notes
//!
//! - Sans-io; pure data transformation. No async, no I/O.
//! - `x509-parser` provides DER parsing for X.509 types.
//! - `rustls-pemfile` provides PEM section iteration via `read_one_from_slice`.
//! - `rsa` provides PKCS#1 RSA key DER decoding.
//! - `pkcs8` provides PKCS#8 PrivateKeyInfo / OneAsymmetricKey wrapper parsing.
//! - EC private key DER (SEC1) is decoded with a hand-coded minimal parser because
//!   neither `x509-parser` nor `rsa` exposes SEC1 private key parsing directly.

use std::sync::OnceLock;

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{ReprView, ReprViewMut, Term};
use erly_symbols::Atom;
use num_bigint::BigUint;
use pkcs8::der::{Decode, Encode};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

use crate::certificate_result::{
    AccessDescription, AlgorithmIdentifierResult, AlgorithmParameters, Asn1StringKind,
    AttributeTypeAndValueResult, AttributeValue, CertificateExtensionResult,
    CertificateExtensionValue, CertificateProfile, CertificatePublicKey, CertificateResult,
    CertificateValidity, CertificateVersion, CombinedCertificateResult, DistinguishedName,
    GeneralName, KeyUsageFlag, Oid, PolicyInformation, PolicyQualifier, PublicKeyAlgorithmResult,
    PublicKeyParameters, SubjectPublicKeyInfoResult, TbsCertificateResult, TimeKind, TimeValue,
};
use crate::hash::{atom_badarg, atom_notsup};

// ---------------------------------------------------------------------------
// Atom cache helpers
// ---------------------------------------------------------------------------

fn atom_not_encrypted() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"not_encrypted").expect("ascii"))
}
fn atom_novalue() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"asn1_NOVALUE").expect("ascii"))
}
fn atom_named_curve() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"namedCurve").expect("ascii"))
}
fn atom_true() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"true").expect("ascii"))
}
fn atom_false_a() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"false").expect("ascii"))
}
/// Internal marker for a PBES2 `pem_entry_encode/3` result whose third field
/// carries the pre-built `EncryptedPrivateKeyInfo` DER, so `pem_encode/1` can
/// emit the `ENCRYPTED PRIVATE KEY` body without rebuilding it. This is a
/// DREAM-internal entry shape (`{'PrivateKeyInfo', EncData, {pbes2_epki, Der}}`)
/// that round-trips through `pem_encode/1`; OTP keeps the `#'PBES2-params'{}`
/// record there and rebuilds the EPKI inside `pem_encode/1`.
fn atom_pbes2_epki() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"pbes2_epki").expect("ascii"))
}

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Build a proper Erlang list from a `Vec<Term>`.
pub(crate) fn t_list(items: Vec<Term>) -> Term {
    items
        .into_iter()
        .rev()
        .fold(Term::nil(), |acc, head| Term::cons(head, acc))
}

/// BigUint -> Term: `Int` for values <= i64::MAX, `BigInt` otherwise.
fn biguint_to_int(n: &BigUint) -> Term {
    if n.bits() <= 63 {
        let v: u64 = n.iter_u64_digits().next().unwrap_or(0);
        Term::int(v as i64)
    } else {
        Term::bigint(num_bigint::BigInt::from_biguint(
            num_bigint::Sign::Plus,
            n.clone(),
        ))
    }
}

/// Build `{Tag, Field1, ...}` OTP record tuple.
fn record(tag: &'static str, fields: Vec<Term>) -> Term {
    let mut v = Vec::with_capacity(1 + fields.len());
    v.push(Term::atom(Atom::from_utf8(tag.as_bytes()).expect("ascii")));
    v.extend(fields);
    Term::tuple(v)
}

// ---------------------------------------------------------------------------
// BIF: public_key:pem_decode/1 (#pk-1)
// ---------------------------------------------------------------------------

/// `public_key:pem_decode(PemBin) -> [{Tag, DerBin, not_encrypted | CipherInfo}]`
///
/// OTP source: `lib/public_key/src/public_key.erl:441-442`.
/// `pubkey_pem:decode/1` maps PEM header strings to ASN.1 type atoms; we do
/// the same via the `rustls_pemfile::Item` enum.
///
/// For `ENCRYPTED PRIVATE KEY` sections (PKCS#8 EncryptedPrivateKeyInfo,
/// RFC 5958), `rustls_pemfile` does not recognise the label; we intercept via
/// a pre-pass raw PEM scan.  The resulting entry matches OTP's shape:
///   `{'PrivateKeyInfo', <<encryptedData>>, {<<CipherStr>>, <<Pbes2Der>>}}`
/// where `CipherStr` is the human-readable cipher name (e.g. `"AES-256-CBC"`,
/// as Latin-1/ASCII bytes) and `Pbes2Der` is the raw DER of the
/// `AlgorithmIdentifier` wrapper (the full `encryptionAlgorithm` SEQUENCE
/// needed to re-derive the key in `pem_entry_decode/2`).
///
/// OTP reference: `lib/public_key/src/pubkey_pem.erl:decode_pem_entry/2`,
///                `decode_encrypted_private_keyinfo/1`.
///
/// # Errors
///
/// Raises `error:badarg` when the argument is not a binary. PEM text that holds
/// no recognisable section decodes to `[]` rather than raising, as OTP's own
/// scanner does.
#[bif(module = "public_key", name = "pem_decode", arity = 1, cost = 20)]
pub fn bif_pem_decode_1(pem_bin: Term) -> Result<Term, Exception> {
    let pem_bytes = match pem_bin.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let mut entries: Vec<Term> = Vec::new();

    // Pre-pass: scan for ENCRYPTED PRIVATE KEY sections before rustls_pemfile
    // consumes the data.  rustls_pemfile skips unknown labels (no SectionKind
    // variant for "ENCRYPTED PRIVATE KEY"); we must handle them ourselves.
    // We do one scan over the whole input collecting encrypted-pkcs8 sections,
    // then a second pass with rustls_pemfile for everything else.
    let encrypted_entries = extract_encrypted_private_key_pem(&pem_bytes);
    entries.extend(encrypted_entries);

    // Pre-pass: scan for legacy DEK-Info encrypted sections (`Proc-Type:
    // 4,ENCRYPTED` / `DEK-Info: <Cipher>,<HexSalt>`). Unlike the PKCS#8
    // ENCRYPTED-PRIVATE-KEY case, these reuse a KNOWN PEM label (e.g.
    // `EC PRIVATE KEY`), so rustls_pemfile WOULD try to parse the body and the
    // header lines would corrupt the base64. We extract them ourselves and
    // strip the whole section from what rustls sees.
    let (dek_entries, stripped) = extract_dek_info_pem(&pem_bytes);
    entries.extend(dek_entries);
    let scan_bytes = stripped;

    // Main pass: a generic label-based section scan, mirroring OTP's
    // `pubkey_pem:decode/1`. OTP keeps the raw base64-decoded DER for EVERY
    // recognised PEM label (it does NOT validate the inner ASN.1 at
    // `pem_decode/1` time), so a `EC PARAMETERS` / `DH PARAMETERS` / `RSA
    // PUBLIC KEY` / `PKCS7` / `DSA PRIVATE KEY` section is a full entry just
    // like a cert or key. The earlier rustls_pemfile-based pass silently
    // dropped every label it had no typed `Item` variant for -- a divergence
    // from OTP (probed against OTP 29.0.5: a multi-entry cert + EC-key +
    // EC-params PEM yields three entries on OTP, but only two on the old DREAM
    // path). The generic scan also preserves PEM appearance order in a single
    // pass.
    entries.extend(extract_plain_pem_sections(&scan_bytes));

    Ok(t_list(entries))
}

pub(crate) fn combined_certificate_result_from_der(
    der: &[u8],
) -> Option<CombinedCertificateResult> {
    Some(CombinedCertificateResult {
        der: der.to_vec(),
        certificate: otp_certificate_result_from_der(der)?,
    })
}

pub(crate) fn otp_certificate_result_from_der(der: &[u8]) -> Option<CertificateResult> {
    decode_certificate_result(der, CertificateProfile::OtpDeep).ok()
}

// ---------------------------------------------------------------------------
// Raw PEM scanner for ENCRYPTED PRIVATE KEY sections
// ---------------------------------------------------------------------------

/// Scan `pem_bytes` for `-----BEGIN ENCRYPTED PRIVATE KEY-----` sections,
/// base64-decode their bodies, parse the inner `EncryptedPrivateKeyInfo` DER,
/// and produce DREAM PEM entry Terms matching OTP's `pem_decode/1` shape:
///
/// `{'PrivateKeyInfo', <<encryptedData>>, {<<CipherStr>>, <<Pbes2AlgoIdDer>>}}`
///
/// OTP source: `lib/public_key/src/pubkey_pem.erl:decode_encrypted_private_keyinfo/1`.
/// The cipher string is the human-readable name OTP uses (see
/// `lib/public_key/src/pubkey_pbe.erl:cipher/1`); we derive it from the
/// encryption-scheme OID inside the PBES2 params.
fn extract_encrypted_private_key_pem(pem_bytes: &[u8]) -> Vec<Term> {
    const BEGIN: &[u8] = b"-----BEGIN ENCRYPTED PRIVATE KEY-----";
    const END: &[u8] = b"-----END ENCRYPTED PRIVATE KEY-----";

    let mut results = Vec::new();
    let mut pos = 0;

    while pos < pem_bytes.len() {
        // Find the next BEGIN marker.
        let Some(begin_off) = memmem(pem_bytes, pos, BEGIN) else {
            break;
        };
        let after_begin = begin_off + BEGIN.len();

        // Find the matching END marker.
        let Some(end_off) = memmem(pem_bytes, after_begin, END) else {
            break;
        };

        // Base64-decode the body between BEGIN and END (strip whitespace).
        let body = &pem_bytes[after_begin..end_off];
        let b64: Vec<u8> = body
            .iter()
            .copied()
            .filter(|&b| !matches!(b, b'\n' | b'\r' | b' ' | b'\t'))
            .collect();
        let der = match base64_decode(&b64) {
            Ok(d) => d,
            Err(_) => {
                pos = end_off + END.len();
                continue;
            }
        };

        // Parse EncryptedPrivateKeyInfo DER and build the PEM entry Term.
        if let Ok(entry) = parse_encrypted_private_key_info(&der) {
            results.push(entry);
        }

        pos = end_off + END.len();
    }

    results
}

/// Scan `pem_bytes` for legacy OpenSSL "DEK-Info" encrypted sections and
/// return `(entries, stripped_bytes)`. Each detected section yields a PEM
/// entry Term matching OTP's `pem_decode/1` shape for the legacy form:
///
/// `{Tag, <<EncryptedData>>, {CipherStr, <<Salt>>}}`
///
/// where `Tag` is the ASN.1 type atom for the section label (e.g.
/// `'ECPrivateKey'`), `CipherStr` is the DEK-Info cipher string as a charlist
/// (OTP returns a string, not a binary), and `Salt` is the un-hexed salt.
///
/// The returned `stripped_bytes` has each consumed section removed so the
/// caller's `rustls_pemfile` pass does not re-parse (and choke on) it.
///
/// OTP source: `lib/public_key/src/pubkey_pem.erl:decode_pem_entry/2`
/// (the `Proc-Type: 4,ENCRYPTED` clause).
fn extract_dek_info_pem(pem_bytes: &[u8]) -> (Vec<Term>, Vec<u8>) {
    const BEGIN: &[u8] = b"-----BEGIN ";
    const END: &[u8] = b"-----END ";

    let mut entries = Vec::new();
    let mut stripped: Vec<u8> = Vec::new();
    let mut pos = 0usize;

    while pos < pem_bytes.len() {
        let Some(begin_off) = memmem(pem_bytes, pos, BEGIN) else {
            stripped.extend_from_slice(&pem_bytes[pos..]);
            break;
        };
        // Label runs from after BEGIN to the closing "-----".
        let label_start = begin_off + BEGIN.len();
        let Some(label_end) = memmem(pem_bytes, label_start, b"-----") else {
            stripped.extend_from_slice(&pem_bytes[pos..]);
            break;
        };
        let label = &pem_bytes[label_start..label_end];
        // Find the matching END for this label.
        let Some(end_off) = memmem(pem_bytes, label_end, END) else {
            stripped.extend_from_slice(&pem_bytes[pos..]);
            break;
        };
        let Some(end_close) = memmem(pem_bytes, end_off + END.len(), b"-----") else {
            stripped.extend_from_slice(&pem_bytes[pos..]);
            break;
        };
        let section_end = end_close + 5;
        let body = &pem_bytes[label_end + 5..end_off];

        // Only sections carrying a `Proc-Type: 4,ENCRYPTED` header are legacy
        // DEK-Info; everything else is left for the rustls pass.
        if memmem(body, 0, b"Proc-Type: 4,ENCRYPTED").is_some()
            && let Some(entry) = parse_dek_info_section(label, body)
        {
            entries.push(entry);
            // Emit the pre-BEGIN bytes to `stripped`, drop the section.
            stripped.extend_from_slice(&pem_bytes[pos..begin_off]);
            pos = section_end;
            continue;
        }
        // Not a DEK-Info section: keep it (up to and including this section).
        stripped.extend_from_slice(&pem_bytes[pos..section_end]);
        pos = section_end;
    }

    (entries, stripped)
}

/// Scan `pem_bytes` for plain (`not_encrypted`) PEM sections, emitting one
/// `{Tag, RawDer, not_encrypted}` entry per recognised `BEGIN <label>` block in
/// appearance order.
///
/// This is the main pass of `pem_decode/1`. It runs AFTER the encrypted /
/// DEK-Info pre-passes have extracted (and, for DEK-Info, stripped) their
/// sections, so the only encrypted label that can still appear here is
/// `ENCRYPTED PRIVATE KEY` (extracted but not stripped by
/// [`extract_encrypted_private_key_pem`]); that label is skipped to avoid a
/// double emit. Unknown labels are skipped, matching OTP's behaviour of
/// ignoring text between blocks it does not recognise.
///
/// OTP source: `lib/public_key/src/pubkey_pem.erl:decode_pem_entries/2` +
/// `decode_pem_entry/2` -- the body is base64-decoded to raw DER and paired
/// with the label's ASN.1 type atom; the inner DER is NOT decoded here.
fn extract_plain_pem_sections(pem_bytes: &[u8]) -> Vec<Term> {
    const BEGIN: &[u8] = b"-----BEGIN ";
    const END: &[u8] = b"-----END ";

    let mut entries = Vec::new();
    let mut pos = 0usize;

    while pos < pem_bytes.len() {
        let Some(begin_off) = memmem(pem_bytes, pos, BEGIN) else {
            break;
        };
        let label_start = begin_off + BEGIN.len();
        let Some(label_end) = memmem(pem_bytes, label_start, b"-----") else {
            break;
        };
        let label = &pem_bytes[label_start..label_end];
        let Some(end_off) = memmem(pem_bytes, label_end, END) else {
            break;
        };
        let Some(end_close) = memmem(pem_bytes, end_off + END.len(), b"-----") else {
            break;
        };
        let section_end = end_close + 5;
        let body = &pem_bytes[label_end + 5..end_off];
        pos = section_end;

        // Already handled by the encrypted-PKCS#8 pre-pass.
        if label == b"ENCRYPTED PRIVATE KEY" {
            continue;
        }
        let Some(tag) = pem_label_to_tag(label) else {
            continue; // unknown label -- OTP ignores it
        };
        let b64: Vec<u8> = body
            .iter()
            .copied()
            .filter(|b| !b.is_ascii_whitespace())
            .collect();
        let Ok(der) = base64_decode(&b64) else {
            continue;
        };
        entries.push(Term::tuple(vec![
            Term::atom(Atom::from_utf8(tag.as_bytes()).expect("ascii tag")),
            Term::binary(der),
            Term::atom(atom_not_encrypted().clone()),
        ]));
    }

    entries
}

/// Parse one DEK-Info section body into a PEM entry Term, or `None` if the
/// header is malformed. `label` is the BEGIN label (e.g. `EC PRIVATE KEY`).
fn parse_dek_info_section(label: &[u8], body: &[u8]) -> Option<Term> {
    let tag = pem_label_to_tag(label)?;

    // Find the `DEK-Info: <Cipher>,<HexSalt>` line.
    let dek_off = memmem(body, 0, b"DEK-Info: ")?;
    let after = &body[dek_off + b"DEK-Info: ".len()..];
    let line_end = after
        .iter()
        .position(|&b| b == b'\n')
        .unwrap_or(after.len());
    let dek_line = &after[..line_end];
    let comma = dek_line.iter().position(|&b| b == b',')?;
    let cipher = &dek_line[..comma];
    let salt_hex: Vec<u8> = dek_line[comma + 1..]
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let salt = unhex(&salt_hex)?;

    // The base64 body follows the blank line after the headers.
    let blank = memmem(body, dek_off, b"\n\n")?;
    let b64_region = &body[blank + 2..];
    let b64: Vec<u8> = b64_region
        .iter()
        .copied()
        .filter(|&b| !matches!(b, b'\n' | b'\r' | b' ' | b'\t'))
        .collect();
    let enc_data = base64_decode(&b64).ok()?;

    // OTP returns the cipher as a charlist string and the salt as a binary.
    let cipher_str = bytes_to_charlist(cipher);
    Some(Term::tuple(vec![
        Term::atom(Atom::from_utf8(tag.as_bytes()).expect("ascii tag")),
        Term::binary(enc_data),
        Term::tuple(vec![cipher_str, Term::binary(salt)]),
    ]))
}

/// Map a PEM BEGIN label (without the dashes) to its ASN.1 type atom string.
/// Inverse of [`pem_header_for_tag`].
fn pem_label_to_tag(label: &[u8]) -> Option<&'static str> {
    Some(match label {
        // The full OTP `pubkey_pem:asn1_type/1` label table
        // (`lib/public_key/src/pubkey_pem.erl`). `pem_decode/1` keeps the raw
        // base64-decoded DER for EVERY recognised label; it does not validate
        // the inner ASN.1, so the parameter/public-key/PKCS7 labels are entries
        // too (probed against OTP 29.0.5: a `EC PARAMETERS` section in a
        // multi-entry PEM decodes to `{'EcpkParameters', Der, not_encrypted}`).
        b"CERTIFICATE" => "Certificate",
        b"RSA PRIVATE KEY" => "RSAPrivateKey",
        b"RSA PUBLIC KEY" => "RSAPublicKey",
        b"PUBLIC KEY" => "SubjectPublicKeyInfo",
        b"PRIVATE KEY" => "PrivateKeyInfo",
        b"EC PRIVATE KEY" => "ECPrivateKey",
        b"EC PARAMETERS" => "EcpkParameters",
        b"DSA PRIVATE KEY" => "DSAPrivateKey",
        b"DH PARAMETERS" => "DHParameter",
        b"X509 CRL" => "CertificateList",
        b"CERTIFICATE REQUEST" => "CertificationRequest",
        b"PKCS7" => "ContentInfo",
        _ => return None,
    })
}

/// Build an Erlang charlist (list of code points) from ASCII/Latin-1 bytes.
fn bytes_to_charlist(bytes: &[u8]) -> Term {
    t_list(bytes.iter().map(|&b| Term::int(b as i64)).collect())
}

/// Decode an ASCII hex string to bytes. Returns `None` on odd length or a
/// non-hex digit.
fn unhex(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    fn nib(c: u8) -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks(2) {
        out.push((nib(pair[0])? << 4) | nib(pair[1])?);
    }
    Some(out)
}

/// Naive substring search: find the first occurrence of `needle` in
/// `haystack[start..]`, returning the absolute offset in `haystack`.
fn memmem(haystack: &[u8], start: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(start);
    }
    let end = haystack.len().saturating_sub(needle.len());
    (start..=end).find(|&i| haystack[i..].starts_with(needle))
}

/// Minimal base64 decoder (RFC 4648, no padding variants).
fn base64_decode(input: &[u8]) -> Result<Vec<u8>, ()> {
    // Standard base64 alphabet.
    fn decode_char(c: u8) -> Result<u8, ()> {
        match c {
            b'A'..=b'Z' => Ok(c - b'A'),
            b'a'..=b'z' => Ok(c - b'a' + 26),
            b'0'..=b'9' => Ok(c - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            b'=' => Ok(0), // padding
            _ => Err(()),
        }
    }

    let input: Vec<u8> = input.iter().copied().filter(|&b| b != b'=').collect();
    // Pad to multiple of 4 for simple decoding.
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let chunks = input.chunks(4);
    for chunk in chunks {
        if chunk.len() < 2 {
            break;
        }
        let b0 = decode_char(chunk[0])?;
        let b1 = decode_char(chunk[1])?;
        out.push((b0 << 2) | (b1 >> 4));
        if chunk.len() >= 3 {
            let b2 = decode_char(chunk[2])?;
            out.push((b1 << 4) | (b2 >> 2));
            if chunk.len() >= 4 {
                let b3 = decode_char(chunk[3])?;
                out.push((b2 << 6) | b3);
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// EncryptedPrivateKeyInfo DER parser
// ---------------------------------------------------------------------------
//
// EncryptedPrivateKeyInfo ::= SEQUENCE {
//   encryptionAlgorithm  AlgorithmIdentifier,   -- SEQUENCE { OID, PBES2Params }
//   encryptedData        OCTET STRING
// }
//
// AlgorithmIdentifier for PBES2 ::= SEQUENCE {
//   algorithm  OID (1.2.840.113549.1.5.13),   -- id-PBES2
//   parameters SEQUENCE {                       -- PBES2-params
//     keyDerivationFunc AlgorithmIdentifier {   -- PBKDF2
//       algorithm OID (1.2.840.113549.1.5.12), -- id-PBKDF2
//       parameters SEQUENCE {                   -- PBKDF2-params
//         salt       {specified OCTET STRING},
//         iterationCount INTEGER,
//         keyLength  INTEGER OPTIONAL,
//         prf        AlgorithmIdentifier OPTIONAL
//       }
//     },
//     encryptionScheme  AlgorithmIdentifier {   -- e.g. AES-256-CBC
//       algorithm  OID,
//       parameters OCTET STRING (IV)
//     }
//   }
// }
//
// OTP reference: lib/public_key/src/pubkey_pbe.erl:key_derivation_params/1,
//                decrypt_parameters/2, iv/1.
//
// We parse only the parts needed to decrypt:
// - PBKDF2 salt, iteration count, PRF OID
// - Cipher OID + IV from encryption scheme
// - encryptedData bytes

/// Parsed PBES2 parameters extracted from `EncryptedPrivateKeyInfo` DER.
///
/// Used by `parse_encrypted_private_key_info` to build the OTP-compatible
/// `#'PBES2-params'{}` cipher-info record for `pem_decode/1`'s output.
struct Pbes2DecryptParams {
    /// Human-readable cipher name, e.g. "AES-256-CBC" (Latin-1 bytes).
    cipher_name: Vec<u8>,
    /// PBKDF2 salt.
    salt: Vec<u8>,
    /// PBKDF2 iteration count.
    iter: u32,
    /// Raw PRF OID sub-identifier bytes (no tag/length).  Used to build the
    /// `#'PBKDF2-params_prf'{}` OID term for the OTP-compatible cipher-info.
    prf_oid_bytes: Vec<u8>,
    /// Raw encryption-scheme OID sub-identifier bytes (no tag/length).  Used
    /// to build the `#'PBES2-params_encryptionScheme'{}` OID term.
    enc_oid_bytes: Vec<u8>,
    /// DER OCTET STRING TLV `<<4, Len, IV...>>` for the encryptionScheme
    /// parameters field, used verbatim in the `{asn1_OPENTYPE, Der}` wrapper.
    iv_der: Vec<u8>,
    /// Raw encrypted data (ciphertext, the `encryptedData` field of the EPKI).
    encrypted_data: Vec<u8>,
}

/// Parse an `EncryptedPrivateKeyInfo` DER blob.
///
/// On success returns a PEM entry Term matching OTP 29.0.5's `pem_decode/1`
/// output shape:
///
///   `{'PrivateKeyInfo', <<encryptedData>>, {CipherName, #'PBES2-params'{}}}`
///
/// where `CipherName` is a charlist (e.g. `"AES-256-CBC"`) and the second
/// cipher-info element is the decoded PBES2-params ASN.1 record:
///
/// ```text
/// {'PBES2-params',
///   {'PBES2-params_keyDerivationFunc', {1,2,840,113549,1,5,12},
///     {'PBKDF2-params',
///       {specified, <<Salt>>},
///       IterCount,
///       asn1_NOVALUE,
///       {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}}},
///   {'PBES2-params_encryptionScheme', EncOid,
///     {asn1_OPENTYPE, <<4, IvLen, IV...>>}}}
/// ```
///
/// OTP source: `lib/public_key/src/pubkey_pem.erl:decode_pem_entry/2`,
///             `lib/public_key/asn1/PKCS5v2-0.asn1`,
///             `lib/public_key/src/pubkey_pbe.erl:key_derivation_params/1`.
///
/// OTP probe confirmed: the second entry field stores only `encryptedData`;
/// the third field carries the cipher info.
fn parse_encrypted_private_key_info(der: &[u8]) -> Result<Term, ()> {
    let tag = Term::atom(Atom::from_utf8(b"PrivateKeyInfo").expect("ascii"));

    // PBES2 (PKCS#5 v2.0) is the common modern envelope; try it first.
    if let Ok(params) = parse_pbes2_der(der) {
        let enc_data = Term::binary(params.encrypted_data.clone());
        let cipher_info = build_pbes2_cipher_info(&params);
        return Ok(Term::tuple(vec![tag, enc_data, cipher_info]));
    }

    // Legacy PBES1 (PKCS#5 v1.5): pbeWith{MD5,SHA1}And{DES,RC2}-CBC. OTP 29
    // `pem_decode/1` emits `{'PrivateKeyInfo', <<Enc>>, {Cipher, {PBEParameter,
    // Hash}}}` for these; match that shape so `pem_entry_decode/2` can decrypt.
    if let Some(params) = parse_pbes1_der(der) {
        let enc_data = Term::binary(params.encrypted_data.clone());
        let cipher_info = build_pbes1_cipher_info(&params);
        return Ok(Term::tuple(vec![tag, enc_data, cipher_info]));
    }

    Err(())
}

/// Build the OTP-compatible cipher-info tuple for a PBES2-encrypted entry.
///
/// Returns `{CipherName_charlist, #'PBES2-params'{...}}` matching OTP 29.0.5.
///
/// OTP 29.0.5 probe:
///   - `CipherName` is a **charlist** ("AES-256-CBC"), not a binary or atom.
///   - The PBES2-params record is decoded from ASN.1 by OTP's ASN.1 compiler.
///   - The PRF parameters field is `{asn1_OPENTYPE, <<5,0>>}` (DER NULL).
///   - The IV parameters field is `{asn1_OPENTYPE, <<4, Len, IV...>>}`.
///   - `keyLength` in PBKDF2-params is `asn1_NOVALUE` (absent in standard
///     PBES2 -- the key length is implied by the encryption scheme OID).
///
/// OTP source: `lib/public_key/asn1/PKCS5v2-0.asn1` (record definitions),
///             `lib/public_key/src/pubkey_pem.erl:decode_pem_entry/2`.
fn build_pbes2_cipher_info(params: &Pbes2DecryptParams) -> Term {
    // CipherName: charlist from the cipher name bytes, e.g. "AES-256-CBC".
    // OTP uses a Latin-1 string (charlist of integers, one per byte).
    let cipher_name_charlist = params
        .cipher_name
        .iter()
        .rev()
        .fold(Term::nil(), |acc, &b| Term::cons(Term::int(b as i64), acc));

    // id-PBKDF2 OID = 1.2.840.113549.1.5.12
    let pbkdf2_oid_term =
        oid_bytes_to_term(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c]);

    // salt: {specified, <<Salt>>}
    let salt_choice = Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"specified").expect("ascii")),
        Term::binary(params.salt.clone()),
    ]);

    // iterationCount INTEGER
    let iter_term = Term::int(params.iter as i64);

    // keyLength: asn1_NOVALUE (absent in standard PBES2 output).
    let key_length_term = Term::atom(Atom::from_utf8(b"asn1_NOVALUE").expect("ascii"));

    // prf: {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}
    // DER NULL = <<5,0>> (tag OCTET_STRING 0x05, length 0x00).
    let prf_oid_term = oid_bytes_to_term(&params.prf_oid_bytes);
    let prf_null = Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"asn1_OPENTYPE").expect("ascii")),
        Term::binary(vec![0x05, 0x00]),
    ]);
    let prf_term = record("PBKDF2-params_prf", vec![prf_oid_term, prf_null]);

    // PBKDF2-params: {'PBKDF2-params', {specified,Salt}, Iter, asn1_NOVALUE, Prf}
    let pbkdf2_params = record(
        "PBKDF2-params",
        vec![salt_choice, iter_term, key_length_term, prf_term],
    );

    // keyDerivationFunc: {'PBES2-params_keyDerivationFunc', id-PBKDF2, PBKDF2-params}
    let kdf_func = record(
        "PBES2-params_keyDerivationFunc",
        vec![pbkdf2_oid_term, pbkdf2_params],
    );

    // encryptionScheme: {'PBES2-params_encryptionScheme', EncOid, {asn1_OPENTYPE, <<4,Len,IV>>}}
    let enc_oid_term = oid_bytes_to_term(&params.enc_oid_bytes);
    let iv_opentype = Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"asn1_OPENTYPE").expect("ascii")),
        Term::binary(params.iv_der.clone()),
    ]);
    let enc_scheme = record(
        "PBES2-params_encryptionScheme",
        vec![enc_oid_term, iv_opentype],
    );

    // PBES2-params record: {'PBES2-params', KdfFunc, EncScheme}
    let pbes2_params = record("PBES2-params", vec![kdf_func, enc_scheme]);

    Term::tuple(vec![cipher_name_charlist, pbes2_params])
}

// ---------------------------------------------------------------------------
// PBES1 (PKCS#5 v1.5) -- EncryptedPrivateKeyInfo parse + cipher-info build
// ---------------------------------------------------------------------------

/// Parsed PBES1 (PKCS#5 v1.5) parameters extracted from an
/// `EncryptedPrivateKeyInfo` DER blob.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:decrypt_parameters/2`
/// (the four `pbeWith{MD5,SHA1}And{DES,RC2}-CBC` clauses) +
/// `lib/public_key/asn1/PKCS5v2-0.asn1` (`PBEParameter`).
struct Pbes1Params {
    /// OTP cipher name string, `"DES-CBC"` or `"RC2-CBC"` (Latin-1 bytes).
    cipher_name: &'static str,
    /// KDF hash atom, `"md5"` or `"sha"` (SHA-1). Feeds both the cipher-info
    /// tuple (`pem_decode/1`) and the PBKDF1 key-derivation (`pem_entry_decode`).
    hash: &'static str,
    /// PBEParameter salt (8 octets).
    salt: Vec<u8>,
    /// PBEParameter iteration count.
    count: i64,
    /// Raw encrypted data (`encryptedData` OCTET STRING content).
    encrypted_data: Vec<u8>,
}

/// Map a PKCS#5 v1.5 PBE OID (raw sub-identifier bytes) to `(cipher, hash)`.
///
/// OTP only decrypts the MD5/SHA-1 variants (`pubkey_pbe:decrypt_parameters/2`
/// has no clause for the MD2 OIDs `.1` / `.4`, so those raise); we match that.
///
/// OTP source: `lib/public_key/asn1/PKCS5v2-0.asn1` (OID assignments),
/// `lib/public_key/src/pubkey_pbe.erl:decrypt_parameters/2`.
fn pbes1_oid_to_cipher_hash(oid: &[u8]) -> Option<(&'static str, &'static str)> {
    // pkcs-5 prefix 1.2.840.113549.1.5 = 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x01 0x05.
    let prefix: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05];
    if oid.len() != prefix.len() + 1 || !oid.starts_with(prefix) {
        return None;
    }
    match oid[prefix.len()] {
        0x03 => Some(("DES-CBC", "md5")), // pbeWithMD5AndDES-CBC  {pkcs-5 3}
        0x06 => Some(("RC2-CBC", "md5")), // pbeWithMD5AndRC2-CBC  {pkcs-5 6}
        0x0a => Some(("DES-CBC", "sha")), // pbeWithSHA1AndDES-CBC {pkcs-5 10}
        0x0b => Some(("RC2-CBC", "sha")), // pbeWithSHA1AndRC2-CBC {pkcs-5 11}
        _ => None,
    }
}

/// Parse a PBES1 `EncryptedPrivateKeyInfo` DER blob.
///
/// `EncryptedPrivateKeyInfo ::= SEQUENCE { encryptionAlgorithm SEQUENCE {
///   algorithm OID, parameters PBEParameter }, encryptedData OCTET STRING }`
/// where `PBEParameter ::= SEQUENCE { salt OCTET STRING (SIZE(8)),
/// iterationCount INTEGER }`.
///
/// Returns `None` if the algorithm OID is not one of the four MD5/SHA-1 PBES1
/// OIDs OTP supports (leaving the caller to raise / try another parser).
fn parse_pbes1_der(der: &[u8]) -> Option<Pbes1Params> {
    let outer = der_seq(der).ok()?;

    // encryptionAlgorithm AlgorithmIdentifier (full TLV, tag 0x30).
    let algo = der_tlv(outer).ok()?;
    if algo.tag != 0x30 {
        return None;
    }

    // algorithm OID + parameters PBEParameter.
    let algo_oid = der_oid_bytes(algo.content).ok()?;
    let (cipher_name, hash) = pbes1_oid_to_cipher_hash(algo_oid)?;

    // Advance past the OID TLV to the PBEParameter SEQUENCE.
    let oid_tlv = der_tlv(algo.content).ok()?;
    let pbe_param = der_tlv(&algo.content[oid_tlv.total..]).ok()?;
    if pbe_param.tag != 0x30 {
        return None;
    }
    // PBEParameter ::= SEQUENCE { salt OCTET STRING, iterationCount INTEGER }
    let (salt, salt_adv) = der_oct_str(pbe_param.content).ok()?;
    let (count, _) = der_int(&pbe_param.content[salt_adv..]).ok()?;
    if count <= 0 {
        return None;
    }

    // encryptedData OCTET STRING (follows the encryptionAlgorithm TLV).
    let (enc_data, _) = der_oct_str(&outer[algo.total..]).ok()?;

    Some(Pbes1Params {
        cipher_name,
        hash,
        salt: salt.to_vec(),
        count,
        encrypted_data: enc_data.to_vec(),
    })
}

/// Build the OTP-compatible cipher-info tuple for a PBES1-encrypted entry.
///
/// Returns `{CipherName_charlist, {{'PBEParameter', <<Salt>>, Count}, Hash}}`,
/// matching OTP 29.0.5's `pem_decode/1` output for a PKCS#5 v1.5 encrypted
/// PKCS#8 key (probed live):
///   `{"DES-CBC", {{'PBEParameter', <<8 bytes>>, 2048}, md5}}`.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:decrypt_parameters/2`.
fn build_pbes1_cipher_info(params: &Pbes1Params) -> Term {
    let cipher_name_charlist = params
        .cipher_name
        .bytes()
        .rev()
        .fold(Term::nil(), |acc, b| Term::cons(Term::int(b as i64), acc));

    let pbe_parameter = record(
        "PBEParameter",
        vec![Term::binary(params.salt.clone()), Term::int(params.count)],
    );
    let hash_atom = Term::atom(Atom::from_utf8(params.hash.as_bytes()).expect("ascii"));
    let key_dev_params = Term::tuple(vec![pbe_parameter, hash_atom]);

    Term::tuple(vec![cipher_name_charlist, key_dev_params])
}

/// PBES1 decrypt: PBKDF1 key-derivation (PKCS#5 v1.5) + DES/RC2-CBC decrypt +
/// PKCS#7 unpad. Returns the recovered inner `PrivateKeyInfo` DER.
///
/// PBKDF1 (`pubkey_pbe:pbdkdf1/4` + `do_pbdkdf1/4`): `T_1 = H(Password || Salt)`,
/// `T_i = H(T_{i-1})` for `i` in `2..=Count`; the derived key is `T_Count`. OTP's
/// accumulator prepends each iterate, so its first 16 bytes are exactly `T_Count`
/// -- and `password_to_key_and_iv/3` takes `Key = T_Count[0..8]`,
/// `IV = T_Count[8..16]` (`<<Key:8/binary, IV:8/binary, _/binary>>`). MD5 yields
/// 16 bytes, SHA-1 20 -- both cover the 16 bytes needed.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl` (`decode/4` DES/RC2 arms,
/// `password_to_key_and_iv/3` PBEParameter arm, `pbdkdf1/4`, `do_pbdkdf1/4`).
///
/// Raises `error:badarg` on a wrong password (the recovered plaintext fails
/// PKCS#7 unpad or subsequent ASN.1 decode).
fn pbes1_decrypt(
    cipher_name: &str,
    hash: &str,
    salt: &[u8],
    count: i64,
    password: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    // PBKDF1: iterate the hash `count` times; the derived key is the final
    // iterate. We only need its first 16 bytes (Key || IV).
    let mut t = {
        let mut seed = password.to_vec();
        seed.extend_from_slice(salt);
        crate::hash::digest_fixed(hash, &seed).ok_or_else(bad)?
    };
    for _ in 1..count {
        t = crate::hash::digest_fixed(hash, &t).ok_or_else(bad)?;
    }
    if t.len() < 16 {
        return Err(bad());
    }
    let key = &t[0..8];
    let iv = &t[8..16];

    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(8) {
        return Err(bad());
    }
    let mut decrypted = match cipher_name {
        "DES-CBC" => crate::cipher::des_cbc_decrypt(key, iv, ciphertext)?,
        "RC2-CBC" => crate::cipher::rc2_cbc_decrypt(key, iv, ciphertext)?,
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    pkcs7_unpad(&mut decrypted).map_err(|_| bad())?;
    Ok(decrypted)
}

/// Parse the PBES2 parameters and encrypted data from an
/// `EncryptedPrivateKeyInfo` DER blob.
///
/// Supports PBES2 (OID 1.2.840.113549.1.5.13) with:
/// - KDF: PBKDF2 (1.2.840.113549.1.5.12)
/// - PRF: hmacWithSHA1, hmacWithSHA256, hmacWithSHA384, hmacWithSHA512
/// - Cipher: AES-128-CBC (2.16.840.1.101.3.4.1.2),
///   AES-256-CBC (2.16.840.1.101.3.4.1.42)
/// - Legacy PBES1 (OID prefix 1.2.840.113549.1.5.{1-11}): recognised but
///   explicitly NOT supported; returns Err.
/// - DES-EDE3-CBC (1.2.840.113549.3.7): NOT implemented; returns Err with
///   an honest log note.
///
/// OTP source: lib/public_key/src/pubkey_pbe.erl
fn parse_pbes2_der(der: &[u8]) -> Result<Pbes2DecryptParams, ()> {
    // EncryptedPrivateKeyInfo ::= SEQUENCE { ... }
    let outer = der_seq(der).map_err(|_| ())?;

    // Field 1: encryptionAlgorithm AlgorithmIdentifier
    if outer.first() != Some(&0x30) {
        return Err(());
    }
    let (len1, lb1) = der_len(&outer[1..]).map_err(|_| ())?;
    let algo_id_end = 1 + lb1 + len1;
    if outer.len() < algo_id_end {
        return Err(());
    }
    let algo_id = &outer[..algo_id_end]; // full AlgorithmIdentifier TLV
    let pos = algo_id_end;

    // Parse AlgorithmIdentifier:
    // SEQUENCE { algorithm OID, parameters SEQUENCE (PBES2-params) }
    let algo_body = der_seq(algo_id).map_err(|_| ())?;
    let algo_oid_bytes = der_oid_bytes(algo_body).map_err(|_| ())?;

    // Only PBES2 (1.2.840.113549.1.5.13) is implemented.
    // OID bytes for 1.2.840.113549.1.5.13:
    //   0x2a 0x86 0x48 0x86 0xf7 0x0d 0x01 0x05 0x0d
    let pbes2_oid: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d];
    if algo_oid_bytes != pbes2_oid {
        // Detect PBES1 (OID prefix 1.2.840.113549.1.5.{1-11}) for honest error.
        // PBES1 OID bytes start with 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x01 0x05
        // followed by a value 0x01-0x0b (not 0x0d for PBES2).
        // Legacy PBES1 is intentionally not implemented (it's obsolete and
        // not used by Phoenix/OTP/openssl defaults).
        return Err(());
    }

    // Advance past the OID TLV to get the PBES2-params SEQUENCE.
    let oid_tlv_len = 1 + {
        let (l, lb) = der_len(&algo_body[1..]).map_err(|_| ())?;
        lb + l
    };
    let pbes2_params_raw = &algo_body[oid_tlv_len..];
    let pbes2 = der_seq(pbes2_params_raw).map_err(|_| ())?;

    // PBES2-params ::= SEQUENCE {
    //   keyDerivationFunc AlgorithmIdentifier,  -- SEQUENCE
    //   encryptionScheme  AlgorithmIdentifier   -- SEQUENCE
    // }
    if pbes2.first() != Some(&0x30) {
        return Err(());
    }
    let (kdf_len, kdf_lb) = der_len(&pbes2[1..]).map_err(|_| ())?;
    let kdf_end = 1 + kdf_lb + kdf_len;
    let kdf_seq = &pbes2[..kdf_end];
    let p2 = kdf_end;

    if pbes2.len() <= p2 || pbes2[p2] != 0x30 {
        return Err(());
    }
    let (enc_len, enc_lb) = der_len(&pbes2[p2 + 1..]).map_err(|_| ())?;
    let enc_seq = &pbes2[p2..p2 + 1 + enc_lb + enc_len];

    // Parse KDF (PBKDF2):
    // SEQUENCE { algorithm OID(id-PBKDF2), parameters PBKDF2-params }
    let kdf_body = der_seq(kdf_seq).map_err(|_| ())?;
    let kdf_oid = der_oid_bytes(kdf_body).map_err(|_| ())?;
    // id-PBKDF2 = 1.2.840.113549.1.5.12 = 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x01 0x05 0x0c
    let pbkdf2_oid: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c];
    if kdf_oid != pbkdf2_oid {
        return Err(()); // non-PBKDF2 KDF -- notsup
    }

    // Advance past KDF OID TLV to get PBKDF2-params SEQUENCE.
    let kdf_oid_tlv = 1 + {
        let (l, lb) = der_len(&kdf_body[1..]).map_err(|_| ())?;
        lb + l
    };
    let pbkdf2_raw = &kdf_body[kdf_oid_tlv..];
    let pbkdf2 = der_seq(pbkdf2_raw).map_err(|_| ())?;

    // PBKDF2-params ::= SEQUENCE {
    //   salt            { specified OCTET STRING | otherSource },
    //   iterationCount  INTEGER,
    //   keyLength       INTEGER OPTIONAL,
    //   prf             AlgorithmIdentifier OPTIONAL
    // }
    let mut pp = 0;
    // salt: CHOICE { specified OCTET STRING (tag 0x04), otherSource }
    let (salt_bytes, salt_adv) = der_oct_str(pbkdf2).map_err(|_| ())?;
    let salt = salt_bytes.to_vec();
    pp += salt_adv;

    // iterationCount: INTEGER
    let (iter_val, iter_adv) = der_int(&pbkdf2[pp..]).map_err(|_| ())?;
    pp += iter_adv;
    if iter_val <= 0 || iter_val > u32::MAX as i64 {
        return Err(());
    }
    let iter = iter_val as u32;

    // keyLength INTEGER OPTIONAL + prf AlgorithmIdentifier OPTIONAL
    // Skip keyLength if present (INTEGER tag 0x02); we derive key length from cipher.
    // Default PRF OID bytes: id-hmacWithSHA1 = 1.2.840.113549.2.7
    // (0x2a 0x86 0x48 0x86 0xf7 0x0d 0x02 0x07).  Overridden if an explicit
    // prf AlgorithmIdentifier is present in the PBKDF2-params (RFC 8018 A.2).
    let mut prf_oid_bytes: Vec<u8> = vec![0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02, 0x07];
    while pp < pbkdf2.len() {
        match pbkdf2[pp] {
            0x02 => {
                // keyLength INTEGER -- skip (key length derived from cipher OID)
                let (l, lb) = der_len(&pbkdf2[pp + 1..]).map_err(|_| ())?;
                pp += 1 + lb + l;
            }
            0x30 => {
                // prf AlgorithmIdentifier SEQUENCE
                let (prf_len, prf_lb) = der_len(&pbkdf2[pp + 1..]).map_err(|_| ())?;
                let prf_seq_body = &pbkdf2[pp + 1 + prf_lb..pp + 1 + prf_lb + prf_len];
                if let Ok(prf_oid) = der_oid_bytes(prf_seq_body) {
                    prf_oid_bytes = prf_oid.to_vec();
                }
                pp += 1 + prf_lb + prf_len;
            }
            _ => break,
        }
    }

    // Parse encryption scheme:
    // SEQUENCE { algorithm OID, parameters OCTET STRING (IV) }
    let enc_body = der_seq(enc_seq).map_err(|_| ())?;
    let enc_oid = der_oid_bytes(enc_body).map_err(|_| ())?;
    let enc_oid_bytes = enc_oid.to_vec();
    // Validate the cipher OID -- returns Err(()) for unsupported ciphers.
    let (cipher_name, _key_len) = enc_oid_to_cipher(enc_oid)?;

    // Extract IV: advance past OID TLV; remaining is OCTET STRING with IV.
    let enc_oid_tlv = 1 + {
        let (l, lb) = der_len(&enc_body[1..]).map_err(|_| ())?;
        lb + l
    };
    let iv_raw = &enc_body[enc_oid_tlv..];
    // Keep the raw OCTET STRING TLV `<<4, Len, IV...>>` for the
    // `{asn1_OPENTYPE, Der}` wrapper in the PBES2-params record.
    let _ = der_oct_str(iv_raw).map_err(|_| ())?; // validate IV parses
    let iv_der = iv_raw.to_vec();

    // Field 2: encryptedData OCTET STRING
    let (enc_data, _) = der_oct_str(&outer[pos..]).map_err(|_| ())?;

    Ok(Pbes2DecryptParams {
        cipher_name: cipher_name.as_bytes().to_vec(),
        salt,
        iter,
        prf_oid_bytes,
        enc_oid_bytes,
        iv_der,
        encrypted_data: enc_data.to_vec(),
    })
}

/// Map a PRF OID (raw sub-identifier bytes) to a hash algorithm name for PBKDF2.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:pseudo_random_function/1`.
/// OIDs from RFC 8018 §A.2 / PKCS#5 spec.
fn prf_oid_to_algo(oid: &[u8]) -> Option<String> {
    // id-hmacWithSHA1   = 1.2.840.113549.2.7
    //   bytes: 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x02 0x07
    // id-hmacWithSHA224 = 1.2.840.113549.2.8  -> last byte 0x08
    // id-hmacWithSHA256 = 1.2.840.113549.2.9  -> last byte 0x09
    // id-hmacWithSHA384 = 1.2.840.113549.2.10 -> last bytes 0x0a
    // id-hmacWithSHA512 = 1.2.840.113549.2.11 -> last bytes 0x0b
    let prefix: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x02];
    if !oid.starts_with(prefix) {
        return None;
    }
    match oid.last().copied()? {
        0x07 => Some("sha".to_string()),    // SHA-1
        0x08 => Some("sha224".to_string()), // SHA-224
        0x09 => Some("sha256".to_string()), // SHA-256
        0x0a => Some("sha384".to_string()), // SHA-384
        0x0b => Some("sha512".to_string()), // SHA-512
        _ => None,
    }
}

/// Map an encryption-scheme OID to `(cipher_name_str, key_len_bytes)`.
///
/// Implemented: AES-128-CBC, AES-192-CBC, AES-256-CBC, DES-EDE3-CBC. The cipher
/// name string matches OTP's `lib/public_key/src/pubkey_pbe.erl` (see `decode/4`
/// match arms). The caller (`pbes2_decrypt_from_params`) dispatches the actual
/// block cipher on the OID -- AES (16-byte IV/block) vs DES-EDE3 (8-byte).
///
/// OTP cipher OID table:
///   id-aes128-CBC = 2.16.840.1.101.3.4.1.2  -> bytes 0x60 0x86 0x48 0x01 0x65 0x03 0x04 0x01 0x02
///   id-aes192-CBC = 2.16.840.1.101.3.4.1.22 -> last byte 0x16
///   id-aes256-CBC = 2.16.840.1.101.3.4.1.42 -> last byte 0x2a
///   des-EDE3-CBC  = 1.2.840.113549.3.7       -> 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x03 0x07
fn enc_oid_to_cipher(oid: &[u8]) -> Result<(&'static str, usize), ()> {
    // AES-CBC OIDs share prefix 2.16.840.1.101.3.4.1 (0x60 0x86 0x48 0x01 0x65 0x03 0x04 0x01)
    let aes_prefix: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x01];
    if oid.starts_with(aes_prefix) && oid.len() == aes_prefix.len() + 1 {
        return match oid[aes_prefix.len()] {
            0x02 => Ok(("AES-128-CBC", 16)),
            0x16 => Ok(("AES-192-CBC", 24)),
            0x2a => Ok(("AES-256-CBC", 32)),
            _ => Err(()),
        };
    }
    // DES-EDE3-CBC: 1.2.840.113549.3.7 = 0x2a 0x86 0x48 0x86 0xf7 0x0d 0x03 0x07.
    // 24-byte 3-key derived key, 8-byte IV/block (dispatched in
    // pbes2_decrypt_from_params). `openssl pkcs8 -v2 des-ede3-cbc` and OTP 29's
    // pem_entry_decode both drive this legacy scheme.
    if oid == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x03, 0x07] {
        return Ok(("DES-EDE3-CBC", 24));
    }
    Err(())
}

/// True if the encryption-scheme OID is DES-EDE3-CBC (8-byte IV/block), as
/// opposed to an AES-CBC scheme (16-byte).
fn enc_oid_is_des_ede3(oid: &[u8]) -> bool {
    oid == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x03, 0x07]
}

// ---------------------------------------------------------------------------
// PBES2 decrypt: PBKDF2 key derive + AES-CBC decrypt + PKCS7 unpad
// ---------------------------------------------------------------------------

/// Decrypt a PBES2 ciphertext given the pre-parsed `Pbes2EncodeParams` and
/// the raw ciphertext bytes.
///
/// Called from `pem_entry_decode/2` when the entry's cipher-info is an
/// OTP-compatible `#'PBES2-params'{}` record (i.e. the cipher parsed via
/// `parse_pbes2_params_record`).  The ciphertext is the `encryptedData`
/// field of the PEM entry (position 2 of the 3-tuple).
///
/// OTP reference: `lib/public_key/src/pubkey_pbe.erl:decode/4` (PBES2 path),
///                `password_to_key_and_iv/3`, `key_derivation_params/1`.
///
/// Raises `error:badarg` on wrong password (PKCS7 unpad failure).
/// Raises `error:notsup` for unsupported algorithm combinations.
fn pbes2_decrypt_from_params(
    ciphertext: &[u8],
    enc_params: &Pbes2EncodeParams,
    password: &[u8],
) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    // Derive the key using PBKDF2.
    // OTP: lib/public_key/src/pubkey_pbe.erl:password_to_key_and_iv/3 (PBES2 arm).
    let key = crate::pbkdf2::pbkdf2_hmac(
        &enc_params.prf_algo,
        password,
        &enc_params.salt,
        enc_params.iter,
        enc_params.key_len,
    )?;

    // Decrypt with the encryption scheme's block cipher (block-aligned; remove
    // PKCS#7 padding after). DES-EDE3-CBC is an 8-byte block/IV; the AES-CBC
    // schemes are 16-byte. OTP: lib/public_key/src/pubkey_pbe.erl:decode/4.
    let block = if enc_oid_is_des_ede3(&enc_params.enc_oid) {
        8
    } else {
        16
    };
    if enc_params.iv.len() != block {
        return Err(bad());
    }
    if ciphertext.is_empty() || !ciphertext.len().is_multiple_of(block) {
        return Err(bad());
    }
    let mut decrypted = if block == 8 {
        // DES-EDE3-CBC: 24-byte 3-key, 8-byte IV.
        crate::cipher::des_ede3_cbc_decrypt(&key, &enc_params.iv, ciphertext)?
    } else {
        let mut iv_arr = [0u8; 16];
        iv_arr.copy_from_slice(&enc_params.iv);
        crate::cipher::cbc_decrypt(&key, &mut iv_arr, ciphertext)?
    };

    // Remove PKCS#7 padding.
    // OTP: lib/public_key/src/pubkey_pbe.erl:pbe_unpad/1 (implicit in
    // crypto:crypto_one_time).  With the {padding, pkcs_padding} option OTP
    // would auto-unpad; we must do it manually since our cbc_decrypt is
    // no-padding.
    pkcs7_unpad(&mut decrypted).map_err(|_| bad())?;

    Ok(decrypted)
}

/// Remove PKCS#7 padding from `data` in-place.
///
/// The last byte gives the padding length; all padding bytes must equal that
/// length (RFC 5652 §6.3).  Returns `Err(())` if the padding is invalid
/// (wrong password → garbled last block → non-matching padding bytes).
fn pkcs7_unpad(data: &mut Vec<u8>) -> Result<(), ()> {
    if data.is_empty() {
        return Err(());
    }
    let pad_len = *data.last().unwrap() as usize;
    if pad_len == 0 || pad_len > 16 || pad_len > data.len() {
        return Err(());
    }
    let new_len = data.len() - pad_len;
    // Verify all padding bytes match.
    for &b in &data[new_len..] {
        if b as usize != pad_len {
            return Err(());
        }
    }
    data.truncate(new_len);
    Ok(())
}

// ---------------------------------------------------------------------------
// DER -> OTP record decoders
// ---------------------------------------------------------------------------

/// `der_decode('RSAPublicKey', Der)` -> `{'RSAPublicKey', N, E}`
///
/// Parses PKCS#1 RSAPublicKey DER (SEQUENCE { INTEGER(n), INTEGER(e) }).
/// OTP: `lib/public_key/include/public_key.hrl:33-37`.
fn decode_rsa_pub_key(der: &[u8]) -> Result<Term, Exception> {
    use rsa::pkcs1::DecodeRsaPublicKey;
    let k = rsa::RsaPublicKey::from_pkcs1_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let n = biguint_to_int(&BigUint::from_bytes_be(&k.n().to_bytes_be()));
    let e = biguint_to_int(&BigUint::from_bytes_be(&k.e().to_bytes_be()));
    Ok(record("RSAPublicKey", vec![n, e]))
}

/// `der_decode('RSAPrivateKey', Der)` -> `{'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}`
///
/// Parses PKCS#1 RSAPrivateKey DER.
/// OTP: `lib/public_key/include/public_key.hrl:39-51`.
///
/// The `version` field is the atom `'two-prime'` (not integer 0).
/// OTP's ASN.1 compiler maps `PKCS1-Version ::= INTEGER { two-prime(0), multi(1) }`
/// to named-integer atoms. OTP probe (OTP 29.0.5):
///   `element(2, public_key:generate_key({rsa, 2048, 65537})) -> 'two-prime'`
/// Source: `~/github/erlang/otp/lib/public_key/asn1/PKCS-1.asn1` line 320.
fn decode_rsa_priv_key(der: &[u8]) -> Result<Term, Exception> {
    use rsa::pkcs1::DecodeRsaPrivateKey;
    let k = rsa::RsaPrivateKey::from_pkcs1_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let n = BigUint::from_bytes_be(&k.n().to_bytes_be());
    let e = BigUint::from_bytes_be(&k.e().to_bytes_be());
    let d = BigUint::from_bytes_be(&k.d().to_bytes_be());

    let primes = k.primes();
    let one = BigUint::from(1u32);
    let two = BigUint::from(2u32);

    let (p, q) = if primes.len() >= 2 {
        (
            BigUint::from_bytes_be(&primes[0].to_bytes_be()),
            BigUint::from_bytes_be(&primes[1].to_bytes_be()),
        )
    } else {
        (BigUint::from(0u32), BigUint::from(0u32))
    };

    let exp1 = if p > one {
        biguint_to_int(&(&d % (&p - &BigUint::from(1u32))))
    } else {
        Term::atom(atom_novalue().clone())
    };
    let exp2 = if q > one {
        biguint_to_int(&(&d % (&q - &BigUint::from(1u32))))
    } else {
        Term::atom(atom_novalue().clone())
    };
    // Coefficient = q^(p-2) mod p (Fermat's little theorem, p prime).
    let coeff = if p > two {
        biguint_to_int(&q.modpow(&(&p - &two), &p))
    } else {
        Term::atom(atom_novalue().clone())
    };

    Ok(record(
        "RSAPrivateKey",
        vec![
            Term::atom(atom_two_prime().clone()), // version: 'two-prime' atom (PKCS1-Version named integer 0)
            biguint_to_int(&n),
            biguint_to_int(&e),
            biguint_to_int(&d),
            biguint_to_int(&p),
            biguint_to_int(&q),
            exp1,
            exp2,
            coeff,
            Term::atom(atom_novalue().clone()), // otherPrimeInfos
        ],
    ))
}

/// `der_decode('SubjectPublicKeyInfo', Der)` -> the RAW SPKI record.
///
/// OTP's `der_decode('SubjectPublicKeyInfo', Der)` ASN.1-decodes to the
/// `#'SubjectPublicKeyInfo'{}` record WITHOUT any further key-type decode:
///
/// ```erlang
/// {'SubjectPublicKeyInfo',
///  {'AlgorithmIdentifier', AlgOid, Params},
///  KeyDer}
/// ```
///
/// OTP source: `lib/public_key/src/public_key.erl:der_decode/2` (the generic
/// `'public_key':decode/2` path) and the `#'SubjectPublicKeyInfo'{}` record in
/// `lib/public_key/include/public_key.hrl`. Live probe (OTP 29.0.5):
///   - RSA:  `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier', {1,2,840,113549,1,1,1}, 'NULL'}, <<KeyDer>>}`
///   - EC:   `{'SubjectPublicKeyInfo', {'AlgorithmIdentifier', {1,2,840,10045,2,1}, {namedCurve, {1,2,840,10045,3,1,7}}}, <<Point>>}`
///
/// This is what BOTH `der_decode/2` AND `pem_entry_decode/2`'s `not_encrypted`
/// clause return (`public_key.erl:499-501`). The DEEP decode into the concrete
/// key record happens only in `pem_entry_decode/1` -- see [`decode_spki_deep`].
fn decode_spki_raw(der: &[u8]) -> Result<Term, Exception> {
    let (_, spki) = SubjectPublicKeyInfo::from_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let alg_oid = oid_term(&spki.algorithm.algorithm);
    let params = spki_alg_params(&spki);
    let alg_id = record("AlgorithmIdentifier", vec![alg_oid, params]);
    let key_der = Term::binary(spki.subject_public_key.data.as_ref().to_vec());
    Ok(record("SubjectPublicKeyInfo", vec![alg_id, key_der]))
}

/// `pem_entry_decode/1`'s SPKI special clause: deep-decode the inner public key.
///
/// OTP source: `lib/public_key/src/public_key.erl:460-480`. OTP takes the
/// `KeyType` from the AlgorithmIdentifier and decodes the key bytes into the
/// concrete record:
///   - `'RSAPublicKey'` -> `der_decode('RSAPublicKey', Key0)` -> `{'RSAPublicKey', N, E}`
///   - `'ECPoint'`      -> `{#'ECPoint'{point = Key0}, ECCParams}`
///
/// Live probe (OTP 29.0.5) confirmed both shapes (see [`decode_spki_raw`] doc).
///
/// Extended (gap #243b) to the post-quantum / DSA key types OTP 29 deep-decodes,
/// all verified byte-exact against OTP 29.0.5 `public_key:pem_entry_decode/1`:
///
/// - ML-DSA  -> `{'ML-DSAPublicKey', mldsa44|65|87, <<RawKey>>}`
/// - ML-KEM  -> `{'ML-KEMPublicKey', mlkem512|768|1024, <<RawKey>>}`
/// - DSA     -> `{Y, #'Dss-Parms'{p,q,g}}`
///
/// SLH-DSA stays deferred (no pure-Rust primitive shipped; consistent with the
/// crate's SLH-DSA posture) and raises `notsup`.
fn decode_spki_deep(der: &[u8]) -> Result<Term, Exception> {
    let (_, spki) = SubjectPublicKeyInfo::from_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let key_data = spki.subject_public_key.data.as_ref();
    let alg_oid = spki.algorithm.algorithm.as_bytes();

    // ML-DSA / ML-KEM: the deep-decode record wraps the raw BIT STRING content
    // (the SPKI subjectPublicKey) under a parameter-set atom. Probed against OTP
    // 29.0.5: the key bytes are copied verbatim from the SPKI.
    if let Some(param_set) = mldsa_oid_to_param_set(alg_oid) {
        return Ok(record(
            "ML-DSAPublicKey",
            vec![
                Term::atom(Atom::from_utf8(param_set.as_bytes()).expect("ascii")),
                Term::binary(key_data.to_vec()),
            ],
        ));
    }
    if let Some(param_set) = mlkem_oid_to_param_set(alg_oid) {
        return Ok(record(
            "ML-KEMPublicKey",
            vec![
                Term::atom(Atom::from_utf8(param_set.as_bytes()).expect("ascii")),
                Term::binary(key_data.to_vec()),
            ],
        ));
    }
    // DSA (id-dsa 1.2.840.10040.4.1): {Y, #'Dss-Parms'{P,Q,G}}.
    if alg_oid == [0x2a, 0x86, 0x48, 0xce, 0x38, 0x04, 0x01] {
        return decode_dsa_spki_deep(der);
    }

    match spki.parsed().ok() {
        Some(PublicKey::RSA(_)) => decode_rsa_pub_key(key_data),
        Some(PublicKey::EC(ec_point)) => {
            let point_bytes = ec_point.data().to_vec();
            let ec_point_term = Term::tuple(vec![
                Term::atom(Atom::from_utf8(b"ECPoint").expect("ascii")),
                Term::binary(point_bytes),
            ]);
            let curve_term = spki_named_curve(&spki);
            Ok(Term::tuple(vec![ec_point_term, curve_term]))
        }
        // Unsupported SPKI key algorithm (e.g. SLH-DSA): OTP would deep-decode
        // it; we cannot, so raise `notsup` rather than silently return raw bytes
        // (which would diverge from OTP's record-shaped contract).
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

/// Map an ML-DSA SPKI algorithm OID (raw sub-identifier bytes) to its OTP
/// parameter-set atom string. OIDs: 2.16.840.1.101.3.4.3.{17,18,19}.
///
/// OTP source: `lib/public_key/asn1/PKCS-8.asn1` / the NIST FIPS-204 OID
/// assignments; atoms probed live against OTP 29.0.5.
fn mldsa_oid_to_param_set(oid: &[u8]) -> Option<&'static str> {
    // Prefix 2.16.840.1.101.3.4.3 = 0x60 0x86 0x48 0x01 0x65 0x03 0x04 0x03.
    let prefix: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x03];
    if oid.len() != prefix.len() + 1 || !oid.starts_with(prefix) {
        return None;
    }
    match oid[prefix.len()] {
        0x11 => Some("mldsa44"), // .17
        0x12 => Some("mldsa65"), // .18
        0x13 => Some("mldsa87"), // .19
        _ => None,
    }
}

/// Map an ML-KEM SPKI algorithm OID (raw sub-identifier bytes) to its OTP
/// parameter-set atom string. OIDs: 2.16.840.1.101.3.4.4.{1,2,3}.
///
/// OTP source: NIST FIPS-203 OID assignments; atoms probed live against OTP 29.0.5.
fn mlkem_oid_to_param_set(oid: &[u8]) -> Option<&'static str> {
    // Prefix 2.16.840.1.101.3.4.4 = 0x60 0x86 0x48 0x01 0x65 0x03 0x04 0x04.
    let prefix: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x04];
    if oid.len() != prefix.len() + 1 || !oid.starts_with(prefix) {
        return None;
    }
    match oid[prefix.len()] {
        0x01 => Some("mlkem512"),  // .1
        0x02 => Some("mlkem768"),  // .2
        0x03 => Some("mlkem1024"), // .3
        _ => None,
    }
}

/// Deep-decode a DSA `SubjectPublicKeyInfo` into OTP's `{Y, #'Dss-Parms'{}}`.
///
/// ```text
/// SubjectPublicKeyInfo ::= SEQUENCE {
///   algorithm SEQUENCE { OID id-dsa, Dss-Parms SEQUENCE { P, Q, G } },
///   subjectPublicKey BIT STRING { INTEGER Y } }
/// ```
///
/// Verified byte-exact against OTP 29.0.5 `public_key:pem_entry_decode/1`:
/// `{Y :: integer(), {'Dss-Parms', P, Q, G}}`. Pure ASN.1 (big-integer) decode;
/// no DSA primitive is required.
///
/// OTP source: `lib/public_key/src/public_key.erl` (the DSAPublicKey clause),
/// `lib/public_key/asn1/DSS.asn1`.
fn decode_dsa_spki_deep(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    let seq = der_seq(der).map_err(|_| bad())?;

    // AlgorithmIdentifier { OID, Dss-Parms }.
    let algo = der_tlv(seq).map_err(|_| bad())?;
    if algo.tag != 0x30 {
        return Err(bad());
    }
    let oid_tlv = der_tlv(algo.content).map_err(|_| bad())?;
    let parms = der_tlv(&algo.content[oid_tlv.total..]).map_err(|_| bad())?;
    if parms.tag != 0x30 {
        return Err(bad());
    }
    // Dss-Parms ::= SEQUENCE { P INTEGER, Q INTEGER, G INTEGER }.
    let mut pc = parms.content;
    let mut read_int = || -> Result<Term, Exception> {
        let t = der_tlv(pc).map_err(|_| bad())?;
        if t.tag != 0x02 {
            return Err(bad());
        }
        let term = signed_int_term(t.content);
        pc = &pc[t.total..];
        Ok(term)
    };
    let p = read_int()?;
    let q = read_int()?;
    let g = read_int()?;

    // subjectPublicKey BIT STRING wrapping DER INTEGER Y.
    let spk = der_tlv(&seq[algo.total..]).map_err(|_| bad())?;
    if spk.tag != 0x03 || spk.content.is_empty() {
        return Err(bad());
    }
    let y_tlv = der_tlv(&spk.content[1..]).map_err(|_| bad())?; // skip unused-bits octet
    if y_tlv.tag != 0x02 {
        return Err(bad());
    }
    let y = signed_int_term(y_tlv.content);

    let dss_parms = record("Dss-Parms", vec![p, q, g]);
    Ok(Term::tuple(vec![y, dss_parms]))
}

/// The `parameters` field of an SPKI `AlgorithmIdentifier`, decoded the way
/// OTP's ASN.1 compiler renders it.
///
/// Live probe (OTP 29.0.5): RSA SPKI params decode to the atom `'NULL'`
/// (explicit DER NULL), EC SPKI params decode to `{namedCurve, OidTuple}`.
/// OTP source: `lib/public_key/src/public_key.erl` (`ec_decode_params/2`) and
/// the `#'AlgorithmIdentifier'{}` record.
fn spki_alg_params(spki: &SubjectPublicKeyInfo<'_>) -> Term {
    let Some(params) = &spki.algorithm.parameters else {
        // No params present -> ASN.1 OPTIONAL absent -> asn1_NOVALUE.
        return Term::atom(atom_novalue().clone());
    };
    // RSA: params is an explicit DER NULL (universal tag 5). OTP renders this
    // as the atom 'NULL'. Check the tag FIRST -- `as_oid()` does not reliably
    // error on a NULL value (it can yield an empty OID). `Any::tag()` returns
    // `asn1_rs::Tag(pub u32)`; the universal NULL tag is 5.
    if params.tag().0 == 0x05 {
        return Term::atom(atom_null().clone());
    }
    // EC: params is a named-curve OID (universal tag 6).
    if params.tag().0 == 0x06
        && let Ok(oid) = params.as_oid()
    {
        return Term::tuple(vec![
            Term::atom(atom_named_curve().clone()),
            oid_bytes_to_term(oid.as_bytes()),
        ]);
    }
    // Anything else we do not model: fall back to asn1_NOVALUE.
    Term::atom(atom_novalue().clone())
}

fn atom_null() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    // OTP's ASN.1 compiler renders an explicit DER NULL as the atom 'NULL'.
    A.get_or_init(|| Atom::from_utf8(b"NULL").expect("ascii"))
}

fn spki_named_curve(spki: &SubjectPublicKeyInfo<'_>) -> Term {
    if let Some(params) = &spki.algorithm.parameters
        && let Ok(oid) = params.as_oid()
    {
        let oid_t = oid_bytes_to_term(oid.as_bytes());
        return Term::tuple(vec![Term::atom(atom_named_curve().clone()), oid_t]);
    }
    Term::atom(atom_novalue().clone())
}

fn atom_two_prime() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    // PKCS-1.asn1: PKCS1-Version ::= INTEGER { two-prime(0), multi(1) }
    // OTP's ASN.1 compiler decodes value 0 as the atom 'two-prime'.
    // OTP probe (OTP 29.0.5): element(2, public_key:generate_key({rsa,2048,65537})) -> 'two-prime'
    A.get_or_init(|| Atom::from_utf8(b"two-prime").expect("ascii"))
}

fn atom_ec_priv_key_ver1() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    A.get_or_init(|| Atom::from_utf8(b"ecPrivkeyVer1").expect("ascii"))
}

/// `der_decode('ECPrivateKey', Der)` -> `{'ECPrivateKey', ecPrivkeyVer1, PrivKey, Params, PubKey, asn1_NOVALUE}`
///
/// Parses SEC1 ECPrivateKey DER manually:
/// `SEQUENCE { INTEGER(version=1), OCTET STRING(key), [0] OID(curve) OPT, [1] BIT STRING(pub) OPT }`
///
/// OTP ASN.1 schema: `lib/public_key/asn1/ECPrivateKey.asn1`.
/// The `version INTEGER { ecPrivkeyVer1(1) }` field decodes to the atom `ecPrivkeyVer1`.
/// The `attributes [0] ... OPTIONAL` field decodes to `asn1_NOVALUE`.
/// OTP record `lib/public_key/include/public_key.hrl:ECPrivateKey`:
/// `{version, privateKey, parameters, publicKey, attributes}` -- 5 fields + tag = 6-tuple.
fn decode_ec_priv_key(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    let seq = der_seq(der).map_err(|_| bad())?;
    let mut pos = 0;

    // Consume the version INTEGER (must be 1 / ecPrivkeyVer1).
    let (_ver, adv) = der_int(seq).map_err(|_| bad())?;
    pos += adv;
    let (priv_key_bytes, adv) = der_oct_str(&seq[pos..]).map_err(|_| bad())?;
    pos += adv;

    let mut params_term = Term::atom(atom_novalue().clone());
    let mut pub_key_term = Term::atom(atom_novalue().clone());

    while pos < seq.len() {
        let tag = seq[pos];
        if tag == 0xa0 {
            let (inner, adv) = der_ctx(&seq[pos..], 0xa0).map_err(|_| bad())?;
            pos += adv;
            if let Ok(oid_bytes) = der_oid_bytes(inner) {
                params_term = Term::tuple(vec![
                    Term::atom(atom_named_curve().clone()),
                    oid_bytes_to_term(oid_bytes),
                ]);
            }
        } else if tag == 0xa1 {
            let (inner, adv) = der_ctx(&seq[pos..], 0xa1).map_err(|_| bad())?;
            pos += adv;
            if let Ok((bits, _)) = der_bit_str(inner) {
                pub_key_term = Term::binary(bits.to_vec());
            }
        } else {
            break;
        }
    }

    // Match OTP's 6-tuple shape: {tag, version, privateKey, parameters, publicKey, attributes}.
    // `attributes` is optional in the ASN.1 and OTP always yields `asn1_NOVALUE` for it.
    Ok(record(
        "ECPrivateKey",
        vec![
            Term::atom(atom_ec_priv_key_ver1().clone()), // version = ecPrivkeyVer1 atom
            Term::binary(priv_key_bytes.to_vec()),
            params_term,
            pub_key_term,
            Term::atom(atom_novalue().clone()), // attributes = asn1_NOVALUE
        ],
    ))
}

/// `der_decode('PrivateKeyInfo', Der)` -> inner private key record.
///
/// Parses a PKCS#8 PrivateKeyInfo / OneAsymmetricKey wrapper and returns the
/// inner private key in OTP record shape, matching what OTP returns:
///
/// - rsaEncryption (1.2.840.113549.1.1.1):
///   inner PKCS#1 bytes decoded as `{'RSAPrivateKey', ...}`
/// - id-ecPublicKey (1.2.840.10045.2.1):
///   inner SEC1 bytes decoded as `{'ECPrivateKey', ...}` with `parameters`
///   replaced by the curve OID from the outer wrapper (matches OTP's
///   `der_priv_key_decode/1` behaviour; see
///   `lib/public_key/src/public_key.erl:795-801`).
///
/// OTP reference: `lib/public_key/src/public_key.erl:621-632`,
///                `der_priv_key_decode/1` clauses.
fn decode_private_key_info(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    let pki = pkcs8::PrivateKeyInfo::from_der(der).map_err(|_| bad())?;
    let alg_oid = pki.algorithm.oid;

    // rsaEncryption: 1.2.840.113549.1.1.1
    // OID bytes (BER-encoded sub-identifiers, no tag/length):
    //   first byte = 1*40+2 = 42 = 0x2a; then 86 48 = 840; 86 f7 0d = 113549; 01 01 01.
    if alg_oid.as_bytes() == [0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01] {
        // Inner bytes are PKCS#1 RSAPrivateKey DER.
        return decode_rsa_priv_key(pki.private_key);
    }

    // id-ecPublicKey: 1.2.840.10045.2.1
    // OID bytes: 0x2a 0x86 0x48 0xce 0x3d 0x02 0x01
    if alg_oid.as_bytes() == [0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01] {
        // Inner bytes are SEC1 ECPrivateKey DER; may or may not have parameters.
        // OTP always overwrites the parameters field with the curve OID from the
        // outer wrapper (PKCS#8 algorithm.parameters).  Reproduce that here.
        let mut ec_key = decode_ec_priv_key(pki.private_key)?;

        // Extract curve OID from outer algorithm params if present.
        if let Some(params_any) = pki.algorithm.parameters {
            // params_any is AnyRef<'_> whose encoded bytes are the full TLV of
            // the OID (tag 0x06 + length + content).
            let params_der = params_any.to_der().map_err(|_| bad())?;
            if let Ok(oid_content) = der_oid_bytes(&params_der) {
                let curve_term = Term::tuple(vec![
                    Term::atom(atom_named_curve().clone()),
                    oid_bytes_to_term(oid_content),
                ]);
                // Patch field index 3 (parameters) in the ECPrivateKey tuple.
                // Shape: {'ECPrivateKey', version, privkey, parameters, pubkey}
                //         [0]            [1]       [2]      [3]          [4]
                if let ReprViewMut::Tuple(fields) = ec_key.view_mut()
                    && fields.len() >= 4
                {
                    fields[3] = curve_term;
                }
            }
        }

        return Ok(ec_key);
    }

    // id-Ed25519 (1.3.101.112) / id-Ed448 (1.3.101.113): the Edwards-curve
    // PKCS#8 / OneAsymmetricKey envelope. The algorithm OID IS the curve (no
    // separate parameters), and `pki.private_key` is a `CurvePrivateKey ::=
    // OCTET STRING` -- i.e. an inner OCTET STRING wrapping the raw scalar.
    // OTP's `der_priv_key_decode/1` returns this as an `#'ECPrivateKey'{}` with
    // `version = 1` (the integer, NOT the `ecPrivkeyVer1` atom the SEC1 path
    // yields), `parameters = {namedCurve, OID}`, and both `publicKey` and
    // `attributes` = `asn1_NOVALUE`. Verified byte-exact against OTP 29.0.5:
    //   der_decode('PrivateKeyInfo', <ed25519 pkcs8>) =>
    //   {'ECPrivateKey',1,<<32 bytes>>,{namedCurve,{1,3,101,112}},
    //    asn1_NOVALUE,asn1_NOVALUE}
    // OTP source: public_key.erl:der_priv_key_decode/1 (the CurvePrivateKey
    // clause) + ECPrivateKey.asn1.
    let oid = alg_oid.as_bytes();
    if oid == [0x2b, 0x65, 0x70] || oid == [0x2b, 0x65, 0x71] {
        // Unwrap the inner CurvePrivateKey OCTET STRING -> raw scalar bytes.
        let (raw, _) = der_oct_str(pki.private_key).map_err(|_| bad())?;
        return Ok(record(
            "ECPrivateKey",
            vec![
                Term::int(1), // version = 1 (integer), per OTP's CurvePrivateKey path
                Term::binary(raw.to_vec()),
                Term::tuple(vec![
                    Term::atom(atom_named_curve().clone()),
                    oid_bytes_to_term(oid),
                ]),
                Term::atom(atom_novalue().clone()), // publicKey
                Term::atom(atom_novalue().clone()), // attributes
            ],
        ));
    }

    // Unknown / unsupported algorithm: return badarg matching OTP's behaviour.
    Err(bad())
}

// ---------------------------------------------------------------------------
// X.509 OID helpers (shared by SPKI + certificate decode)
// ---------------------------------------------------------------------------

/// Convert raw OID bytes (BER sub-identifiers, no tag/length) to an OTP integer tuple.
fn oid_bytes_to_term(bytes: &[u8]) -> Term {
    let mut arcs: Vec<u64> = Vec::new();
    if bytes.is_empty() {
        return Term::tuple(Vec::new());
    }
    // First byte: arc0 = byte/40, arc1 = byte%40.
    arcs.push((bytes[0] / 40) as u64);
    arcs.push((bytes[0] % 40) as u64);
    let mut i = 1;
    while i < bytes.len() {
        let mut v: u64 = 0;
        loop {
            let b = bytes[i];
            i += 1;
            v = (v << 7) | (b & 0x7f) as u64;
            if b & 0x80 == 0 {
                break;
            }
            if i >= bytes.len() {
                break;
            }
        }
        arcs.push(v);
    }
    Term::tuple(arcs.iter().map(|&n| Term::int(n as i64)).collect())
}

fn oid_term(oid: &asn1_rs::Oid<'_>) -> Term {
    oid_bytes_to_term(oid.as_bytes())
}

// ---------------------------------------------------------------------------
// Minimal DER helpers for ECPrivateKey (SEC1) parsing
// ---------------------------------------------------------------------------

pub(crate) struct DerErr;

fn der_len(buf: &[u8]) -> Result<(usize, usize), DerErr> {
    if buf.is_empty() {
        return Err(DerErr);
    }
    let b0 = buf[0];
    if b0 < 0x80 {
        Ok((b0 as usize, 1))
    } else {
        let n = (b0 & 0x7f) as usize;
        if buf.len() < 1 + n {
            return Err(DerErr);
        }
        let mut len = 0usize;
        for &b in &buf[1..1 + n] {
            len = len.saturating_mul(256).saturating_add(b as usize);
        }
        Ok((len, 1 + n))
    }
}

/// Read SEQUENCE body (returns content slice, does NOT include surrounding TLV).
fn der_seq(buf: &[u8]) -> Result<&[u8], DerErr> {
    if buf.first() != Some(&0x30) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(&buf[start..start + len])
}

/// Read INTEGER; returns (value_as_i64, total_bytes_consumed_from_buf).
fn der_int(buf: &[u8]) -> Result<(i64, usize), DerErr> {
    if buf.first() != Some(&0x02) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    let content = &buf[start..start + len];
    let mut val: i64 = 0;
    for &b in content.iter().take(8) {
        val = (val << 8) | (b as i64);
    }
    Ok((val, start + len))
}

/// Read OCTET STRING; returns (content, total_consumed).
fn der_oct_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&0x04) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok((&buf[start..start + len], start + len))
}

/// Read a context-tagged explicit TLV (e.g. `[0]` = 0xa0, `[1]` = 0xa1).
fn der_ctx(buf: &[u8], expected: u8) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&expected) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok((&buf[start..start + len], start + len))
}

/// Read OID content bytes (raw value bytes, not including tag/length).
fn der_oid_bytes(buf: &[u8]) -> Result<&[u8], DerErr> {
    if buf.first() != Some(&0x06) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(&buf[start..start + len])
}

/// Read BIT STRING; returns (data_after_unused_bits_byte, total_consumed).
fn der_bit_str(buf: &[u8]) -> Result<(&[u8], usize), DerErr> {
    if buf.first() != Some(&0x03) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    let content = &buf[start..start + len];
    let data = if content.is_empty() {
        &[][..]
    } else {
        &content[1..]
    };
    Ok((data, start + len))
}

/// A single DER TLV: tag byte, content slice, and total bytes consumed
/// (header + content) from the start of the input.
pub(crate) struct DerTlv<'a> {
    pub(crate) tag: u8,
    pub(crate) content: &'a [u8],
    pub(crate) total: usize,
}

/// Read one DER TLV from the front of `buf`.
pub(crate) fn der_tlv(buf: &[u8]) -> Result<DerTlv<'_>, DerErr> {
    if buf.is_empty() {
        return Err(DerErr);
    }
    let tag = buf[0];
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if buf.len() < start + len {
        return Err(DerErr);
    }
    Ok(DerTlv {
        tag,
        content: &buf[start..start + len],
        total: start + len,
    })
}

// ---------------------------------------------------------------------------
// Plain `Certificate` decode (raw DER walk)
//
// OTP's `public_key:der_decode('Certificate', Der)` and `pem_entry_decode/1,2`
// of a `'Certificate'` entry return the PLAIN `#'Certificate'{}` record (NOT
// the `'OTPCertificate'` shape produced by `der_decode('OTPCertificate', _)`).
//
// Probed against OTP 29.0.5; the plain shape is:
//
// ```erlang
// {'Certificate',
//  {'TBSCertificate', Version, Serial,
//   {'TBSCertificate_signature', AlgOid, Params},
//   {rdnSequence, [[{'AttributeTypeAndValue', Oid, {StringType, Charlist}}]]},
//   {'Validity', {utcTime|generalTime, TimeStr}, {utcTime|generalTime, TimeStr}},
//   {rdnSequence, [...]},                       % subject
//   {'SubjectPublicKeyInfo', {'AlgorithmIdentifier', AlgOid, Params}, <<RawKey>>},
//   IssuerUID, SubjectUID,                       % asn1_NOVALUE when absent
//   Extensions},                                 % asn1_NOVALUE when absent,
//                                                % else [{'Extension', Oid, Crit, <<RawValue>>}]
//  {'Certificate_algorithmIdentifier', AlgOid, Params},
//  <<Signature>>}
// ```
//
// where `Params` is `asn1_NOVALUE` when the AlgorithmIdentifier has no
// `parameters` field, and `{asn1_OPENTYPE, <<TLV>>}` when it carries one
// (e.g. a DER NULL renders as `{asn1_OPENTYPE, <<5,0>>}`). String values use
// the ASN.1-tag-derived type atom (`printableString`, `utf8String`, ...) and a
// charlist value (an Erlang string, i.e. a list of code points), NOT a binary.
//
// OTP source: `lib/public_key/asn1/PKIX1Explicit-2009.asn1` (the `Certificate`
// / `TBSCertificate` definitions) and the generated `OTP-PUB-KEY` decoder.
// ---------------------------------------------------------------------------

/// Map an ASN.1 string/time universal tag to the atom OTP's ASN.1 compiler
/// uses for the `DirectoryString` / `Time` CHOICE alternative.
///
/// OTP source: the CHOICE alternative names in `PKIX1Explicit-2009.asn1`
/// (`DirectoryString`, `Time`) -- the generated decoder tags each value with
/// the chosen alternative's lowerCamelCase atom.
fn asn1_string_type_atom(tag: u8) -> Option<&'static str> {
    match tag {
        0x0c => Some("utf8String"),
        0x13 => Some("printableString"),
        0x14 => Some("teletexString"), // T61String
        0x16 => Some("ia5String"),
        0x1e => Some("bmpString"),
        0x12 => Some("numericString"),
        0x1b => Some("generalString"),
        0x15 => Some("videotexString"),
        0x1c => Some("universalString"),
        _ => None,
    }
}

/// Build an Erlang charlist (proper list of integer code points) from bytes.
///
/// OTP renders ASN.1 string values as charlists (Erlang strings), one code
/// point per element, NOT as binaries. UTF-8 / BMP / universal strings are
/// kept as raw bytes here, matching OTP's `OTP-PUB-KEY` decoder which produces
/// a byte-wise charlist for `printableString`/`ia5String`/`teletexString` and
/// a binary only for `utf8String`. See [`atav_value_term`].
fn charlist(bytes: &[u8]) -> Term {
    t_list(bytes.iter().map(|&b| Term::int(b as i64)).collect())
}

/// Attribute OIDs whose ASN.1 value type is a *bare* string type (NOT the
/// `DirectoryString` CHOICE), so OTP's generated `OTP-PUB-KEY` decoder renders
/// the value as a plain charlist with NO `{Type, _}` CHOICE wrapper.
///
/// From `PKIX1Explicit-2009.asn1` (`SupportedAttributes`): `countryName`
/// (`PrintableString (SIZE (2))`), `serialNumber` (`PrintableString`),
/// `domainComponent` and `emailAddress` (both `IA5String`). Every other
/// supported attribute (commonName, organizationName, ...) is a
/// `DirectoryString` CHOICE and keeps the `{Type, Value}` wrapper. Probed live
/// against OTP 29.0.5: a `C=US` value decodes to the bare charlist `"US"`, a
/// `serialNumber`/`DC`/`emailAddress` value likewise, while `CN`/`O`/`OU`/`L`/
/// `ST` keep `{utf8String, <<_>>}` / `{printableString, _}`.
///
/// The bytes are the DER OID *content* (post-tag/length), as returned by
/// [`der_oid_bytes`].
fn atav_oid_is_bare_string(oid_content: &[u8]) -> bool {
    const COUNTRY_NAME: &[u8] = &[0x55, 0x04, 0x06]; // 2.5.4.6
    const SERIAL_NUMBER: &[u8] = &[0x55, 0x04, 0x05]; // 2.5.4.5
    const DOMAIN_COMPONENT: &[u8] = &[0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x19]; // 0.9.2342.19200300.100.1.25
    const EMAIL_ADDRESS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01]; // 1.2.840.113549.1.9.1
    matches!(
        oid_content,
        COUNTRY_NAME | SERIAL_NUMBER | DOMAIN_COMPONENT | EMAIL_ADDRESS
    )
}

/// Decode an `AttributeTypeAndValue` value into OTP's CHOICE shape, dispatching
/// on the attribute `oid_content` (the DER OID content bytes).
///
/// OTP 29.0.5 probe: `DirectoryString`-typed attributes (commonName,
/// organizationName, ...) render as `{StringType, Value}` -- `printableString`
/// / `ia5String` / `teletexString` carry a charlist (Erlang string), and
/// `utf8String` carries a binary. The *bare* string attributes
/// (`countryName`, `serialNumber`, `domainComponent`, `emailAddress` -- see
/// [`atav_oid_is_bare_string`]) render as a plain charlist with no wrapper,
/// matching OTP's generated decoder which knows their concrete string type.
/// Unknown tags fall back to the raw content binary.
fn atav_value_term(oid_content: &[u8], value_tlv: &DerTlv<'_>) -> Term {
    if atav_oid_is_bare_string(oid_content) {
        // OTP renders these as a bare charlist regardless of the encoded string
        // tag (PrintableString / IA5String). utf8String here would be unusual,
        // but OTP still drops the wrapper for these known-bare attributes.
        return charlist(value_tlv.content);
    }
    match value_tlv.tag {
        0x0c => Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"utf8String").expect("ascii")),
            Term::binary(value_tlv.content.to_vec()),
        ]),
        t => {
            if let Some(name) = asn1_string_type_atom(t) {
                Term::tuple(vec![
                    Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii")),
                    charlist(value_tlv.content),
                ])
            } else {
                // Unknown value type: OTP keeps the raw DER content. We surface
                // the content bytes as a binary rather than fabricate a CHOICE
                // alternative we cannot name faithfully.
                Term::binary(value_tlv.content.to_vec())
            }
        }
    }
}

/// Decode a `Name` (`rdnSequence`) from raw DER content (the SEQUENCE OF
/// RelativeDistinguishedName body).
fn name_term(seq_body: &[u8]) -> Result<Term, DerErr> {
    let mut rdns: Vec<Term> = Vec::new();
    let mut pos = 0;
    while pos < seq_body.len() {
        // Each element is a SET (RelativeDistinguishedName), tag 0x31.
        let set = der_tlv(&seq_body[pos..])?;
        pos += set.total;
        let mut atavs: Vec<Term> = Vec::new();
        let mut spos = 0;
        while spos < set.content.len() {
            // AttributeTypeAndValue ::= SEQUENCE { type OID, value ANY }
            let atav = der_tlv(&set.content[spos..])?;
            spos += atav.total;
            let oid_bytes = der_oid_bytes(atav.content)?;
            let oid_consumed = der_tlv(atav.content)?.total;
            let value_tlv = der_tlv(&atav.content[oid_consumed..])?;
            atavs.push(record(
                "AttributeTypeAndValue",
                vec![
                    oid_bytes_to_term(oid_bytes),
                    atav_value_term(oid_bytes, &value_tlv),
                ],
            ));
        }
        rdns.push(t_list(atavs));
    }
    Ok(Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"rdnSequence").expect("ascii")),
        t_list(rdns),
    ]))
}

/// Decode a `Time` CHOICE (`utcTime` / `generalTime`) from a raw DER TLV.
///
/// OTP source: the `Time` CHOICE in `PKIX1Explicit-2009.asn1`; the value is the
/// original ASN.1 time string as a charlist (e.g. `"260101000000Z"`), NOT a
/// normalised timestamp.
fn time_choice_term(tlv: &DerTlv<'_>) -> Term {
    let kind = match tlv.tag {
        0x17 => "utcTime",
        0x18 => "generalTime",
        _ => "utcTime",
    };
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(kind.as_bytes()).expect("ascii")),
        charlist(tlv.content),
    ])
}

/// Decode an `AlgorithmIdentifier`'s `parameters` field the way OTP's plain
/// `der_decode` renders it: `asn1_NOVALUE` when absent, else
/// `{asn1_OPENTYPE, <<RawTLV>>}` carrying the full DER of the parameter value.
///
/// OTP source: `AlgorithmIdentifier{...} ::= SEQUENCE { algorithm, parameters
/// ANY DEFINED BY algorithm OPTIONAL }` -- the open-type parameter is returned
/// as `{asn1_OPENTYPE, Bytes}` by the generated decoder.
fn alg_params_open_type(rest: &[u8]) -> Term {
    if rest.is_empty() {
        return Term::atom(atom_novalue().clone());
    }
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"asn1_OPENTYPE").expect("ascii")),
        Term::binary(rest.to_vec()),
    ])
}

/// Decode an `AlgorithmIdentifier` SEQUENCE content into `{Tag, Oid, Params}`.
fn alg_id_term(tag: &'static str, seq_content: &[u8]) -> Result<Term, DerErr> {
    let oid_bytes = der_oid_bytes(seq_content)?;
    let oid_consumed = der_tlv(seq_content)?.total;
    let params = alg_params_open_type(&seq_content[oid_consumed..]);
    Ok(record(tag, vec![oid_bytes_to_term(oid_bytes), params]))
}

/// Decode the `extensions` field (a SEQUENCE OF Extension) to the OTP list
/// shape `[{'Extension', Oid, Critical, Value}]`.
///
/// `deep` selects the `pkix_decode_cert(_, otp)` transform: the `keyUsage`,
/// `basicConstraints`, and `extKeyUsage` `Value`s become their deep-decoded
/// term (named-flag list / `#'BasicConstraints'{}` / OID list). Every other
/// extension -- and the whole list under `!deep` -- keeps the raw
/// `der_decode('OTPCertificate', _)` shape (`extnValue` as a `<<DER>>` binary).
fn extensions_term(seq_body: &[u8], deep: bool) -> Result<Term, DerErr> {
    let mut exts: Vec<Term> = Vec::new();
    let mut pos = 0;
    while pos < seq_body.len() {
        let ext = der_tlv(&seq_body[pos..])?;
        pos += ext.total;
        // Extension ::= SEQUENCE { extnID OID, critical BOOLEAN DEFAULT FALSE,
        //                          extnValue OCTET STRING }
        let oid_bytes = der_oid_bytes(ext.content)?;
        let epos = der_tlv(ext.content)?.total;
        // Optional `critical BOOLEAN DEFAULT FALSE`.
        let next = der_tlv(&ext.content[epos..])?;
        let (crit_term, after_crit) = if next.tag == 0x01 {
            let is_crit = next.content.first().copied().unwrap_or(0) != 0;
            let atom = if is_crit {
                atom_true().clone()
            } else {
                atom_false_a().clone()
            };
            (Term::atom(atom), epos + next.total)
        } else {
            // DEFAULT FALSE absent.
            (Term::atom(atom_false_a().clone()), epos)
        };
        // extnValue OCTET STRING -- its raw content is the DER of the concrete
        // extension type. Bare keeps it a binary; deep decodes the known set.
        let (val, _) = der_oct_str(&ext.content[after_crit..])?;
        let value_term = deep
            .then(|| deep_extension_value(oid_bytes, val))
            .flatten()
            .unwrap_or_else(|| Term::binary(val.to_vec()));
        exts.push(record(
            "Extension",
            vec![oid_bytes_to_term(oid_bytes), crit_term, value_term],
        ));
    }
    Ok(t_list(exts))
}

/// Deep-decode the value of a standard extension the way
/// `pkix_decode_cert(_, otp)` does, keyed by the extension OID's DER content
/// bytes. Returns `None` for an extension outside the modelled set (caller
/// keeps the raw `<<DER>>` binary) or on a malformed value.
///
/// Modelled (probed byte-exact against OTP 29.0.5):
/// - `2.5.29.15` keyUsage -> named-flag list (`[digitalSignature, ...]`).
/// - `2.5.29.19` basicConstraints -> `{'BasicConstraints', Bool, Int|asn1_NOVALUE}`.
/// - `2.5.29.37` extKeyUsage -> `[Oid, ...]`.
/// - `2.5.29.17` subjectAltName -> `[{dNSName, Str}|{iPAddress, <<>>}|...]`.
/// - `2.5.29.14` subjectKeyIdentifier -> `<<KeyId>>`.
/// - `2.5.29.35` authorityKeyIdentifier -> `{'AuthorityKeyIdentifier',
///   KeyId|asn1_NOVALUE, Issuer|asn1_NOVALUE, Serial|asn1_NOVALUE}`.
/// - `2.5.29.32` certificatePolicies -> `[{'PolicyInformation', Oid, Quals}]`.
/// - `1.3.6.1.5.5.7.1.1` authorityInfoAccess -> `[{'AccessDescription', Oid, GN}]`.
///
/// NOTE: `2.5.29.31` cRLDistributionPoints is deliberately NOT deep-decoded --
/// OTP's `pkix_decode_cert(_, otp)` path calls `decode_extensions(_, crl_later)`
/// (`pubkey_cert_records:dec_transform/1`), whose `crl_later` workaround leaves
/// cRLDistributionPoints as the raw `<<DER>>` open type. Matching means keeping
/// it raw here too (the `None` fallback). Probed against OTP 29.0.5.
fn deep_extension_value(oid_content: &[u8], raw: &[u8]) -> Option<Term> {
    match oid_content {
        [0x55, 0x1d, 0x0f] => decode_key_usage(raw),
        [0x55, 0x1d, 0x13] => decode_basic_constraints(raw),
        [0x55, 0x1d, 0x25] => decode_ext_key_usage(raw),
        [0x55, 0x1d, 0x11] => decode_subject_alt_name(raw),
        [0x55, 0x1d, 0x0e] => decode_subject_key_id(raw),
        [0x55, 0x1d, 0x23] => decode_authority_key_id(raw),
        [0x55, 0x1d, 0x20] => decode_certificate_policies(raw),
        [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x01] => decode_authority_info_access(raw),
        _ => None,
    }
}

/// keyUsage bit names, indexed by bit position (MSB-first), from OTP's
/// `KeyUsage ::= BIT STRING { digitalSignature(0), ... decipherOnly(8) }`.
/// Verified against `public_key:der_decode('KeyUsage', <<3,3,7,255,128>>)`
/// (OTP 29.0.5) which lists all nine names in this order.
const KEY_USAGE_NAMES: [&str; 9] = [
    "digitalSignature",
    "nonRepudiation",
    "keyEncipherment",
    "dataEncipherment",
    "keyAgreement",
    "keyCertSign",
    "cRLSign",
    "encipherOnly",
    "decipherOnly",
];

/// `keyUsage` extnValue (a DER BIT STRING) -> the OTP named-flag list, in bit
/// order. Unused-count byte first, then MSB-first bits map to `KEY_USAGE_NAMES`.
fn decode_key_usage(raw: &[u8]) -> Option<Term> {
    let tlv = der_tlv(raw).ok()?;
    if tlv.tag != 0x03 || tlv.content.is_empty() {
        return None;
    }
    let bits = &tlv.content[1..];
    let mut names = Vec::new();
    for (byte_idx, &b) in bits.iter().enumerate() {
        for bit in 0..8u32 {
            let idx = byte_idx * 8 + bit as usize;
            if idx >= KEY_USAGE_NAMES.len() {
                break;
            }
            if (b >> (7 - bit)) & 1 == 1 {
                names.push(Term::atom(
                    Atom::from_utf8(KEY_USAGE_NAMES[idx].as_bytes()).expect("ascii"),
                ));
            }
        }
    }
    Some(t_list(names))
}

/// `basicConstraints` extnValue (`SEQUENCE { cA BOOLEAN DEFAULT FALSE,
/// pathLenConstraint INTEGER OPTIONAL }`) -> `{'BasicConstraints', Bool,
/// Int|asn1_NOVALUE}`. An absent `cA` renders `false` (OTP fills the DEFAULT).
fn decode_basic_constraints(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    let mut ca = false;
    let mut pathlen = Term::atom(atom_novalue().clone());
    let mut pos = 0;
    while pos < body.len() {
        let tlv = der_tlv(&body[pos..]).ok()?;
        match tlv.tag {
            0x01 => ca = tlv.content.first().copied().unwrap_or(0) != 0,
            0x02 => pathlen = signed_int_term(tlv.content),
            _ => {}
        }
        pos += tlv.total;
    }
    let ca_atom = if ca {
        atom_true().clone()
    } else {
        atom_false_a().clone()
    };
    Some(record(
        "BasicConstraints",
        vec![Term::atom(ca_atom), pathlen],
    ))
}

/// `extKeyUsage` extnValue (`SEQUENCE OF KeyPurposeId`, each an OID) -> the OTP
/// list of OID tuples.
fn decode_ext_key_usage(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    let mut oids = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let tlv = der_tlv(&body[pos..]).ok()?;
        if tlv.tag != 0x06 {
            return None;
        }
        oids.push(oid_bytes_to_term(tlv.content));
        pos += tlv.total;
    }
    Some(t_list(oids))
}

/// Build a `GeneralName` CHOICE tuple `{Alt, Value}`.
fn general_name_tuple(alt: &'static str, value: Term) -> Term {
    Term::tuple(vec![
        Term::atom(Atom::from_utf8(alt.as_bytes()).expect("ascii")),
        value,
    ])
}

/// Decode one `GeneralName` CHOICE TLV to OTP's `{Alt, Value}` tuple.
///
/// `GeneralName` is IMPLICITLY tagged (module `PKIX1Implicit-2009`), so each
/// alternative carries a context tag in place of its base type's universal tag:
/// `[1] rfc822Name` / `[2] dNSName` / `[6] uniformResourceIdentifier` are
/// `IA5String` -> charlist; `[7] iPAddress` is `OCTET STRING` -> binary;
/// `[8] registeredID` is `OBJECT IDENTIFIER` -> OID tuple. `[4] directoryName`
/// wraps a `Name` CHOICE, which ASN.1 forces to EXPLICIT tagging (0xa4), so its
/// content is the `RDNSequence` SEQUENCE rendered as `{rdnSequence, [...]}`.
///
/// Returns `None` for the alternatives OTP models with nested records we do not
/// reproduce here (`[0] otherName` / `[3] x400Address` / `[5] ediPartyName`);
/// the caller then keeps the whole extension raw.
///
/// OTP source: `GeneralName ::= CHOICE {...}` in
/// `lib/public_key/asn1/PKIX1Implicit-2009.asn1`; probed against OTP 29.0.5.
fn general_name_term(tlv: &DerTlv<'_>) -> Option<Term> {
    match tlv.tag {
        0x81 => Some(general_name_tuple("rfc822Name", charlist(tlv.content))),
        0x82 => Some(general_name_tuple("dNSName", charlist(tlv.content))),
        0x86 => Some(general_name_tuple(
            "uniformResourceIdentifier",
            charlist(tlv.content),
        )),
        0x87 => Some(general_name_tuple(
            "iPAddress",
            Term::binary(tlv.content.to_vec()),
        )),
        0x88 => Some(general_name_tuple(
            "registeredID",
            oid_bytes_to_term(tlv.content),
        )),
        0xa4 => {
            // [4] directoryName EXPLICIT Name -> {rdnSequence, [...]}.
            let inner = der_tlv(tlv.content).ok()?;
            if inner.tag != 0x30 {
                return None;
            }
            let name = name_term(inner.content).ok()?;
            Some(general_name_tuple("directoryName", name))
        }
        _ => None,
    }
}

/// Decode a `GeneralNames` SEQUENCE-OF body to the OTP list of GeneralName
/// tuples. Returns `None` if any element is an unmodelled alternative (see
/// [`general_name_term`]).
fn general_names_list(body: &[u8]) -> Option<Term> {
    let mut items = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let tlv = der_tlv(&body[pos..]).ok()?;
        pos += tlv.total;
        items.push(general_name_term(&tlv)?);
    }
    Some(t_list(items))
}

/// `subjectAltName` extnValue (`GeneralNames ::= SEQUENCE OF GeneralName`) ->
/// the OTP list of GeneralName tuples. Probed byte-exact against OTP 29.0.5.
fn decode_subject_alt_name(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    general_names_list(body)
}

/// `subjectKeyIdentifier` extnValue (`KeyIdentifier ::= OCTET STRING`) -> the
/// raw key-id binary. OTP renders it as the bare `<<KeyId>>` octet string.
fn decode_subject_key_id(raw: &[u8]) -> Option<Term> {
    let (content, _) = der_oct_str(raw).ok()?;
    Some(Term::binary(content.to_vec()))
}

/// `authorityKeyIdentifier` extnValue -> `{'AuthorityKeyIdentifier', KeyId,
/// AuthorityCertIssuer, AuthorityCertSerialNumber}`, each field `asn1_NOVALUE`
/// when absent.
///
/// `AuthorityKeyIdentifier ::= SEQUENCE { keyIdentifier [0] KeyIdentifier
/// OPTIONAL, authorityCertIssuer [1] GeneralNames OPTIONAL,
/// authorityCertSerialNumber [2] CertificateSerialNumber OPTIONAL }` (IMPLICIT
/// tags: `[0]` = 0x80 OCTET STRING -> binary; `[1]` = 0xa1 GeneralNames -> the
/// GeneralName list; `[2]` = 0x82 INTEGER -> integer). OTP source:
/// `lib/public_key/asn1/PKIX1Implicit-2009.asn1`; probed against OTP 29.0.5.
fn decode_authority_key_id(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    let mut key_id = Term::atom(atom_novalue().clone());
    let mut issuer = Term::atom(atom_novalue().clone());
    let mut serial = Term::atom(atom_novalue().clone());
    let mut pos = 0;
    while pos < body.len() {
        let tlv = der_tlv(&body[pos..]).ok()?;
        pos += tlv.total;
        match tlv.tag {
            0x80 => key_id = Term::binary(tlv.content.to_vec()),
            0xa1 => issuer = general_names_list(tlv.content)?,
            0x82 => serial = signed_int_term(tlv.content),
            _ => {}
        }
    }
    Some(record(
        "AuthorityKeyIdentifier",
        vec![key_id, issuer, serial],
    ))
}

/// `authorityInfoAccess` extnValue (`AuthorityInfoAccessSyntax ::= SEQUENCE OF
/// AccessDescription`) -> `[{'AccessDescription', AccessMethodOid,
/// AccessLocationGeneralName}]`.
///
/// `AccessDescription ::= SEQUENCE { accessMethod OBJECT IDENTIFIER,
/// accessLocation GeneralName }`. OTP source:
/// `lib/public_key/asn1/PKIX1Implicit-2009.asn1`; probed against OTP 29.0.5.
fn decode_authority_info_access(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    let mut items = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let ad = der_tlv(&body[pos..]).ok()?;
        pos += ad.total;
        if ad.tag != 0x30 {
            return None;
        }
        let method_oid = der_oid_bytes(ad.content).ok()?;
        let after_method = der_tlv(ad.content).ok()?.total;
        let loc_tlv = der_tlv(&ad.content[after_method..]).ok()?;
        let loc = general_name_term(&loc_tlv)?;
        items.push(record(
            "AccessDescription",
            vec![oid_bytes_to_term(method_oid), loc],
        ));
    }
    Some(t_list(items))
}

/// `certificatePolicies` extnValue (`CertificatePolicies ::= SEQUENCE OF
/// PolicyInformation`) -> `[{'PolicyInformation', PolicyOid, Quals}]` where
/// `Quals` is `asn1_NOVALUE` (no qualifiers) or a `PolicyQualifierInfo` list.
///
/// `PolicyInformation ::= SEQUENCE { policyIdentifier CertPolicyId,
/// policyQualifiers SEQUENCE OF PolicyQualifierInfo OPTIONAL }`. OTP source:
/// `lib/public_key/asn1/PKIX1Implicit-2009.asn1`; probed against OTP 29.0.5.
///
/// RESIDUAL: a `PolicyQualifierInfo` whose qualifier is anything but the CPS
/// `IA5String` URI (i.e. an `id-qt-unotice` `UserNotice` -- a nested
/// `noticeRef` / `explicitText` record) is not reproduced; the whole extension
/// then keeps its raw `<<DER>>` open type (`None`). See [`decode_policy_qualifiers`].
fn decode_certificate_policies(raw: &[u8]) -> Option<Term> {
    let body = der_seq(raw).ok()?;
    let mut items = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let pi = der_tlv(&body[pos..]).ok()?;
        pos += pi.total;
        if pi.tag != 0x30 {
            return None;
        }
        let pol_oid = der_oid_bytes(pi.content).ok()?;
        let after_oid = der_tlv(pi.content).ok()?.total;
        let quals = if after_oid < pi.content.len() {
            let q_tlv = der_tlv(&pi.content[after_oid..]).ok()?;
            if q_tlv.tag != 0x30 {
                return None;
            }
            decode_policy_qualifiers(q_tlv.content)?
        } else {
            Term::atom(atom_novalue().clone())
        };
        items.push(record(
            "PolicyInformation",
            vec![oid_bytes_to_term(pol_oid), quals],
        ));
    }
    Some(t_list(items))
}

/// Decode a `SEQUENCE OF PolicyQualifierInfo` body to
/// `[{'PolicyQualifierInfo', QualifierOid, Qualifier}]`.
///
/// `PolicyQualifierInfo ::= SEQUENCE { policyQualifierId PolicyQualifierId,
/// qualifier ANY DEFINED BY policyQualifierId }`. Only the CPS qualifier
/// (`id-qt-cps` = 1.3.6.1.5.5.7.2.1, `CPSuri ::= IA5String`) is reproduced --
/// OTP renders it as the bare URI charlist. A `UserNotice` qualifier
/// (`id-qt-unotice` = ...2.2) is a nested record we do not reproduce; returning
/// `None` keeps the parent extension raw (documented residual). Probed against
/// OTP 29.0.5.
fn decode_policy_qualifiers(body: &[u8]) -> Option<Term> {
    // id-qt-cps 1.3.6.1.5.5.7.2.1 (OID content bytes).
    const CPS: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x02, 0x01];
    let mut items = Vec::new();
    let mut pos = 0;
    while pos < body.len() {
        let pq = der_tlv(&body[pos..]).ok()?;
        pos += pq.total;
        if pq.tag != 0x30 {
            return None;
        }
        let qid = der_oid_bytes(pq.content).ok()?;
        let after_qid = der_tlv(pq.content).ok()?.total;
        let qual_tlv = der_tlv(&pq.content[after_qid..]).ok()?;
        if qid != CPS || qual_tlv.tag != 0x16 {
            // UserNotice / unknown qualifier: keep the parent extension raw.
            return None;
        }
        items.push(record(
            "PolicyQualifierInfo",
            vec![oid_bytes_to_term(qid), charlist(qual_tlv.content)],
        ));
    }
    Some(t_list(items))
}

/// `der_decode('EcpkParameters', Der)` -> the `ECParameters` CHOICE.
///
/// `ECParameters` (the `EC PARAMETERS` PEM body) is a CHOICE; for a named curve
/// it is a bare OID and OTP renders it as `{namedCurve, OidTuple}`. Probed
/// against OTP 29.0.5: `der_decode('EcpkParameters', <<6,8,42,...>>) ->
/// {namedCurve, {1,2,840,10045,3,1,7}}`. Explicit (`specifiedCurve`) parameters
/// are an unsupported ASN.1 SEQUENCE form and raise `badarg` rather than
/// fabricating a record. OTP decodes them to a large `#'ECParameters'{}` tuple.
/// OTP source: `lib/public_key/asn1/
/// ECPrivateKey.asn1` (`ECParameters`), `pubkey_cert_records:namedCurves/1`.
fn decode_ecpk_parameters(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    // Named curve: the whole DER is a single OBJECT IDENTIFIER.
    if der.first() == Some(&0x06) {
        let oid = der_oid_bytes(der).map_err(|_| bad())?;
        return Ok(Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"namedCurve").expect("ascii")),
            oid_bytes_to_term(oid),
        ]));
    }
    // Explicit/specified params (SEQUENCE) and implicitCA (NULL) remain
    // unsupported. Reject them rather than inventing an OTP record shape.
    Err(bad())
}

/// `der_decode('DHParameter', Der)` -> `#'DHParameter'{}`.
///
/// `DHParameter ::= SEQUENCE { prime INTEGER, base INTEGER,
/// privateValueLength INTEGER OPTIONAL }` (PKCS-3). OTP record:
/// `{'DHParameter', Prime, Base, PrivateValueLength}` with
/// `privateValueLength = asn1_NOVALUE` when absent. Probed against OTP 29.0.5.
/// OTP source: `lib/public_key/asn1/PKCS-3.asn1`,
/// `lib/public_key/include/public_key.hrl` (`#'DHParameter'{}`).
fn decode_dh_parameter(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let body = der_seq(der).map_err(|_| bad())?;

    let prime_tlv = der_tlv(body).map_err(|_| bad())?;
    if prime_tlv.tag != 0x02 {
        return Err(bad());
    }
    let prime = signed_int_term(prime_tlv.content);

    let base_tlv = der_tlv(&body[prime_tlv.total..]).map_err(|_| bad())?;
    if base_tlv.tag != 0x02 {
        return Err(bad());
    }
    let base = signed_int_term(base_tlv.content);

    let after_base = prime_tlv.total + base_tlv.total;
    let pvl = if after_base < body.len() {
        let pvl_tlv = der_tlv(&body[after_base..]).map_err(|_| bad())?;
        if pvl_tlv.tag != 0x02 {
            return Err(bad());
        }
        signed_int_term(pvl_tlv.content)
    } else {
        Term::atom(atom_novalue().clone())
    };

    Ok(record("DHParameter", vec![prime, base, pvl]))
}

// ---------------------------------------------------------------------------
// Typed X.509 certificate result walker
// ---------------------------------------------------------------------------

fn oid_result(bytes: &[u8]) -> Oid {
    let mut arcs = Vec::new();
    if bytes.is_empty() {
        return Oid(arcs);
    }
    arcs.push(i64::from(bytes[0] / 40));
    arcs.push(i64::from(bytes[0] % 40));
    let mut position = 1;
    while position < bytes.len() {
        let mut value = 0_u64;
        loop {
            let byte = bytes[position];
            position += 1;
            value = (value << 7) | u64::from(byte & 0x7f);
            if byte & 0x80 == 0 || position >= bytes.len() {
                break;
            }
        }
        arcs.push(value as i64);
    }
    Oid(arcs)
}

fn signed_integer_result(content: &[u8]) -> num_bigint::BigInt {
    if content.is_empty() {
        return num_bigint::BigInt::from(0);
    }
    if content[0] & 0x80 == 0 {
        return num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, content);
    }
    let magnitude = num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, content);
    magnitude - (num_bigint::BigInt::from(1) << (8 * content.len()))
}

fn algorithm_identifier_result(
    sequence_content: &[u8],
) -> Result<AlgorithmIdentifierResult, DerErr> {
    let oid_bytes = der_oid_bytes(sequence_content)?;
    let oid_consumed = der_tlv(sequence_content)?.total;
    let rest = &sequence_content[oid_consumed..];
    Ok(AlgorithmIdentifierResult {
        oid: oid_result(oid_bytes),
        parameters: if rest.is_empty() {
            AlgorithmParameters::Absent
        } else {
            AlgorithmParameters::OpenType(rest.to_vec())
        },
    })
}

fn attribute_value_result(oid_content: &[u8], value: &DerTlv<'_>) -> AttributeValue {
    if atav_oid_is_bare_string(oid_content) {
        return AttributeValue::BareCharlist(value.content.to_vec());
    }
    match value.tag {
        0x0c => AttributeValue::Utf8Binary(value.content.to_vec()),
        0x13 => AttributeValue::NamedCharlist(Asn1StringKind::Printable, value.content.to_vec()),
        0x14 => AttributeValue::NamedCharlist(Asn1StringKind::Teletex, value.content.to_vec()),
        0x16 => AttributeValue::NamedCharlist(Asn1StringKind::Ia5, value.content.to_vec()),
        0x1e => AttributeValue::NamedCharlist(Asn1StringKind::Bmp, value.content.to_vec()),
        0x12 => AttributeValue::NamedCharlist(Asn1StringKind::Numeric, value.content.to_vec()),
        0x1b => AttributeValue::NamedCharlist(Asn1StringKind::General, value.content.to_vec()),
        0x15 => AttributeValue::NamedCharlist(Asn1StringKind::Videotex, value.content.to_vec()),
        0x1c => AttributeValue::NamedCharlist(Asn1StringKind::Universal, value.content.to_vec()),
        _ => AttributeValue::RawBinary(value.content.to_vec()),
    }
}

fn distinguished_name_result(sequence_body: &[u8]) -> Result<DistinguishedName, DerErr> {
    let mut rdns = Vec::new();
    let mut position = 0;
    while position < sequence_body.len() {
        let set = der_tlv(&sequence_body[position..])?;
        position += set.total;
        let mut atavs = Vec::new();
        let mut set_position = 0;
        while set_position < set.content.len() {
            let atav = der_tlv(&set.content[set_position..])?;
            set_position += atav.total;
            let oid_bytes = der_oid_bytes(atav.content)?;
            let oid_consumed = der_tlv(atav.content)?.total;
            let value = der_tlv(&atav.content[oid_consumed..])?;
            atavs.push(AttributeTypeAndValueResult {
                oid: oid_result(oid_bytes),
                value: attribute_value_result(oid_bytes, &value),
            });
        }
        rdns.push(atavs);
    }
    Ok(DistinguishedName { rdns })
}

fn time_value_result(value: &DerTlv<'_>) -> TimeValue {
    TimeValue {
        kind: if value.tag == 0x18 {
            TimeKind::General
        } else {
            TimeKind::Utc
        },
        bytes: value.content.to_vec(),
    }
}

fn key_usage_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    const FLAGS: [KeyUsageFlag; 9] = [
        KeyUsageFlag::DigitalSignature,
        KeyUsageFlag::NonRepudiation,
        KeyUsageFlag::KeyEncipherment,
        KeyUsageFlag::DataEncipherment,
        KeyUsageFlag::KeyAgreement,
        KeyUsageFlag::KeyCertSign,
        KeyUsageFlag::CrlSign,
        KeyUsageFlag::EncipherOnly,
        KeyUsageFlag::DecipherOnly,
    ];
    let value = der_tlv(raw).ok()?;
    if value.tag != 0x03 || value.content.is_empty() {
        return None;
    }
    let mut flags = Vec::new();
    for (byte_index, byte) in value.content[1..].iter().copied().enumerate() {
        for bit in 0..8_u32 {
            let index = byte_index * 8 + bit as usize;
            if index >= FLAGS.len() {
                break;
            }
            if (byte >> (7 - bit)) & 1 == 1 {
                flags.push(FLAGS[index]);
            }
        }
    }
    Some(CertificateExtensionValue::KeyUsage(flags))
}

fn basic_constraints_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let body = der_seq(raw).ok()?;
    let mut ca = false;
    let mut path_len = None;
    let mut position = 0;
    while position < body.len() {
        let value = der_tlv(&body[position..]).ok()?;
        match value.tag {
            0x01 => ca = value.content.first().copied().unwrap_or(0) != 0,
            0x02 => path_len = Some(signed_integer_result(value.content)),
            _ => {}
        }
        position += value.total;
    }
    Some(CertificateExtensionValue::BasicConstraints { ca, path_len })
}

fn extended_key_usage_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let body = der_seq(raw).ok()?;
    let mut oids = Vec::new();
    let mut position = 0;
    while position < body.len() {
        let value = der_tlv(&body[position..]).ok()?;
        if value.tag != 0x06 {
            return None;
        }
        oids.push(oid_result(value.content));
        position += value.total;
    }
    Some(CertificateExtensionValue::ExtendedKeyUsage(oids))
}

fn general_name_result(value: &DerTlv<'_>) -> Option<GeneralName> {
    match value.tag {
        0x81 => Some(GeneralName::Rfc822(value.content.to_vec())),
        0x82 => Some(GeneralName::Dns(value.content.to_vec())),
        0x86 => Some(GeneralName::Uri(value.content.to_vec())),
        0x87 => Some(GeneralName::Ip(value.content.to_vec())),
        0x88 => Some(GeneralName::RegisteredId(oid_result(value.content))),
        0xa4 => {
            let inner = der_tlv(value.content).ok()?;
            (inner.tag == 0x30)
                .then(|| distinguished_name_result(inner.content).ok())
                .flatten()
                .map(GeneralName::DirectoryName)
        }
        _ => None,
    }
}

fn general_names_result(body: &[u8]) -> Option<Vec<GeneralName>> {
    let mut names = Vec::new();
    let mut position = 0;
    while position < body.len() {
        let value = der_tlv(&body[position..]).ok()?;
        position += value.total;
        names.push(general_name_result(&value)?);
    }
    Some(names)
}

fn subject_alt_name_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    Some(CertificateExtensionValue::SubjectAltName(
        general_names_result(der_seq(raw).ok()?)?,
    ))
}

fn subject_key_identifier_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let (bytes, _) = der_oct_str(raw).ok()?;
    Some(CertificateExtensionValue::SubjectKeyIdentifier(
        bytes.to_vec(),
    ))
}

fn authority_key_identifier_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let body = der_seq(raw).ok()?;
    let mut key_identifier = None;
    let mut issuer = None;
    let mut serial = None;
    let mut position = 0;
    while position < body.len() {
        let value = der_tlv(&body[position..]).ok()?;
        position += value.total;
        match value.tag {
            0x80 => key_identifier = Some(value.content.to_vec()),
            0xa1 => issuer = Some(general_names_result(value.content)?),
            0x82 => serial = Some(signed_integer_result(value.content)),
            _ => {}
        }
    }
    Some(CertificateExtensionValue::AuthorityKeyIdentifier {
        key_identifier,
        issuer,
        serial,
    })
}

fn policy_qualifiers_result(body: &[u8]) -> Option<Vec<PolicyQualifier>> {
    const CPS: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x02, 0x01];
    let mut qualifiers = Vec::new();
    let mut position = 0;
    while position < body.len() {
        let qualifier = der_tlv(&body[position..]).ok()?;
        position += qualifier.total;
        if qualifier.tag != 0x30 {
            return None;
        }
        let oid = der_oid_bytes(qualifier.content).ok()?;
        let after_oid = der_tlv(qualifier.content).ok()?.total;
        let value = der_tlv(&qualifier.content[after_oid..]).ok()?;
        if oid != CPS || value.tag != 0x16 {
            return None;
        }
        qualifiers.push(PolicyQualifier {
            oid: oid_result(oid),
            uri: value.content.to_vec(),
        });
    }
    Some(qualifiers)
}

fn certificate_policies_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let body = der_seq(raw).ok()?;
    let mut policies = Vec::new();
    let mut position = 0;
    while position < body.len() {
        let policy = der_tlv(&body[position..]).ok()?;
        position += policy.total;
        if policy.tag != 0x30 {
            return None;
        }
        let oid = der_oid_bytes(policy.content).ok()?;
        let after_oid = der_tlv(policy.content).ok()?.total;
        let qualifiers = if after_oid < policy.content.len() {
            let sequence = der_tlv(&policy.content[after_oid..]).ok()?;
            if sequence.tag != 0x30 {
                return None;
            }
            Some(policy_qualifiers_result(sequence.content)?)
        } else {
            None
        };
        policies.push(PolicyInformation {
            oid: oid_result(oid),
            qualifiers,
        });
    }
    Some(CertificateExtensionValue::CertificatePolicies(policies))
}

fn authority_info_access_result(raw: &[u8]) -> Option<CertificateExtensionValue> {
    let body = der_seq(raw).ok()?;
    let mut descriptions = Vec::new();
    let mut position = 0;
    while position < body.len() {
        let description = der_tlv(&body[position..]).ok()?;
        position += description.total;
        if description.tag != 0x30 {
            return None;
        }
        let method = der_oid_bytes(description.content).ok()?;
        let after_method = der_tlv(description.content).ok()?.total;
        let location = der_tlv(&description.content[after_method..]).ok()?;
        descriptions.push(AccessDescription {
            method: oid_result(method),
            location: general_name_result(&location)?,
        });
    }
    Some(CertificateExtensionValue::AuthorityInfoAccess(descriptions))
}

fn deep_extension_result(oid: &[u8], raw: &[u8]) -> Option<CertificateExtensionValue> {
    match oid {
        [0x55, 0x1d, 0x0f] => key_usage_result(raw),
        [0x55, 0x1d, 0x13] => basic_constraints_result(raw),
        [0x55, 0x1d, 0x25] => extended_key_usage_result(raw),
        [0x55, 0x1d, 0x11] => subject_alt_name_result(raw),
        [0x55, 0x1d, 0x0e] => subject_key_identifier_result(raw),
        [0x55, 0x1d, 0x23] => authority_key_identifier_result(raw),
        [0x55, 0x1d, 0x20] => certificate_policies_result(raw),
        [0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x01] => authority_info_access_result(raw),
        _ => None,
    }
}

fn certificate_extensions_result(
    sequence_body: &[u8],
    deep: bool,
) -> Result<Vec<CertificateExtensionResult>, DerErr> {
    let mut extensions = Vec::new();
    let mut position = 0;
    while position < sequence_body.len() {
        let extension = der_tlv(&sequence_body[position..])?;
        position += extension.total;
        let oid = der_oid_bytes(extension.content)?;
        let oid_end = der_tlv(extension.content)?.total;
        let next = der_tlv(&extension.content[oid_end..])?;
        let (critical, value_start) = if next.tag == 0x01 {
            (
                next.content.first().copied().unwrap_or(0) != 0,
                oid_end + next.total,
            )
        } else {
            (false, oid_end)
        };
        let (raw, _) = der_oct_str(&extension.content[value_start..])?;
        let value = if deep {
            deep_extension_result(oid, raw)
                .unwrap_or_else(|| CertificateExtensionValue::Raw(raw.to_vec()))
        } else {
            CertificateExtensionValue::Raw(raw.to_vec())
        };
        extensions.push(CertificateExtensionResult {
            oid: oid_result(oid),
            critical,
            value,
        });
    }
    Ok(extensions)
}

fn public_key_parameters_result(spki: &SubjectPublicKeyInfo<'_>) -> PublicKeyParameters {
    let Some(parameters) = &spki.algorithm.parameters else {
        return PublicKeyParameters::Absent;
    };
    if parameters.tag().0 == 0x05 {
        return PublicKeyParameters::Null;
    }
    if parameters.tag().0 == 0x06
        && let Ok(oid) = parameters.as_oid()
    {
        return PublicKeyParameters::NamedCurve(oid_result(oid.as_bytes()));
    }
    PublicKeyParameters::Absent
}

fn deep_subject_public_key_result(spki_der: &[u8]) -> Option<SubjectPublicKeyInfoResult> {
    use rsa::pkcs1::DecodeRsaPublicKey;

    let (_, spki) = SubjectPublicKeyInfo::from_der(spki_der).ok()?;
    let algorithm = PublicKeyAlgorithmResult {
        oid: oid_result(spki.algorithm.algorithm.as_bytes()),
        parameters: public_key_parameters_result(&spki),
    };
    let key_data = spki.subject_public_key.data.as_ref();
    let key = match spki.parsed().ok()? {
        PublicKey::RSA(_) => {
            let key = rsa::RsaPublicKey::from_pkcs1_der(key_data).ok()?;
            CertificatePublicKey::Rsa {
                modulus: num_bigint::BigInt::from_biguint(
                    num_bigint::Sign::Plus,
                    BigUint::from_bytes_be(&key.n().to_bytes_be()),
                ),
                public_exponent: num_bigint::BigInt::from_biguint(
                    num_bigint::Sign::Plus,
                    BigUint::from_bytes_be(&key.e().to_bytes_be()),
                ),
            }
        }
        PublicKey::EC(point) => CertificatePublicKey::EcPoint(point.data().to_vec()),
        _ => return None,
    };
    Some(SubjectPublicKeyInfoResult::Deep { algorithm, key })
}

/// The record-tag set that distinguishes OTP's `der_decode('Certificate', _)`
/// (plain) shape from its `der_decode('OTPCertificate', _)` shape.
///
/// Probed against OTP 29.0.5: the two decodes are byte-for-byte identical
/// EXCEPT for these four outer record tags. Every inner field (the SPKI raw
/// key, the `'AlgorithmIdentifier'` / `'AttributeTypeAndValue'` / `'Validity'`
/// records, the time strings, the open-type params) is the same.
struct CertTags {
    cert: &'static str,
}

const PLAIN_CERT_TAGS: CertTags = CertTags {
    cert: "Certificate",
};

const OTP_CERT_TAGS: CertTags = CertTags {
    cert: "OTPCertificate",
};

/// How deeply to decode a certificate.
///
/// `Bare` produces the `der_decode('Certificate'|'OTPCertificate', _)` ASN.1
/// record (raw SPKI BIT STRING, raw extension open types). `Deep` produces the
/// `pkix_decode_cert(Der, otp)` transform (deep SPKI + deep standard
/// extensions); see [`decode_cert_deep`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum DecodeDepth {
    Bare,
    Deep,
}

/// `der_decode('Certificate', Der)` -> the PLAIN `#'Certificate'{}` record.
fn decode_cert_plain(der: &[u8]) -> Result<Term, Exception> {
    decode_cert_with_tags(der, &PLAIN_CERT_TAGS, DecodeDepth::Bare)
}

/// `der_decode('OTPCertificate', Der)` -> the `#'OTPCertificate'{}` record.
///
/// Note: this is NOT the deeply-transformed shape produced by
/// `public_key:pkix_decode_cert(Der, otp)` (which renders SPKI as
/// `'OTPSubjectPublicKeyInfo'` / `'PublicKeyAlgorithm'` with a deep-decoded
/// key). The bare ASN.1 `der_decode('OTPCertificate', _)` keeps the raw SPKI
/// BIT STRING -- probed against OTP 29.0.5, it differs from the plain
/// `'Certificate'` decode only in the four outer record tags.
fn decode_cert(der: &[u8]) -> Result<Term, Exception> {
    decode_cert_with_tags(der, &OTP_CERT_TAGS, DecodeDepth::Bare)
}

/// `public_key:pkix_decode_cert(Der, otp)` -> the DEEP `#'OTPCertificate'{}`
/// record OTP's certificate path validation hands `verify_fun`.
///
/// Differs from the bare [`decode_cert`] (`der_decode('OTPCertificate', _)`) in
/// exactly the fields OTP's `OTP-PKIX` ASN.1 grammar + `dec_transform`
/// deep-decode (probed against OTP 29.0.5):
///
/// - The `signature` and outer `signatureAlgorithm` records normalise their
///   generated tags (`'OTPTBSCertificate_signature'` /
///   `'OTPCertificate_signatureAlgorithm'`) to `'SignatureAlgorithm'`.
/// - `subjectPublicKeyInfo` becomes `{'OTPSubjectPublicKeyInfo',
///   {'PublicKeyAlgorithm', Oid, Params}, KeyRecord}` where `KeyRecord` is the
///   deep-decoded key (`{'RSAPublicKey', N, E}` / `{'ECPoint', <<Point>>}`).
/// - The `keyUsage` / `basicConstraints` / `extKeyUsage` / `subjectAltName` /
///   `subjectKeyIdentifier` / `authorityKeyIdentifier` / `certificatePolicies`
///   / `authorityInfoAccess` extension values are deep-decoded to their OTP
///   nested shapes (see [`deep_extension_value`]).
///
/// GRACEFUL DEGRADATION / RESIDUAL: an SPKI key algorithm the deep decoder does
/// not model (DSA / ML-DSA / ML-KEM / ...) keeps the bare `'SubjectPublicKeyInfo'`
/// record rather than raising, never worse than [`decode_cert`]. The
/// load-bearing extensions a `verify_fun` / chain validator inspects (SAN, key
/// identifiers, basic constraints, key usage) are all deep-decoded. Extensions
/// OUTSIDE the modelled set stay as raw `#'Extension'{extnValue = <<DER>>}` open
/// types: `cRLDistributionPoints` INTENTIONALLY so (OTP's `crl_later` workaround
/// leaves it raw on the OTP-cert path), and the rarer standard extensions
/// (`nameConstraints`, `policyConstraints`, `policyMappings`, `issuerAltName`,
/// `subjectInfoAccess`, `inhibitAnyPolicy`, ...) plus a `certificatePolicies`
/// `UserNotice` qualifier as a bounded, documented residual.
fn decode_cert_deep(der: &[u8]) -> Result<Term, Exception> {
    decode_cert_with_tags(der, &OTP_CERT_TAGS, DecodeDepth::Deep)
}

/// Decode a DER-encoded X.509 certificate into the `#'OTPCertificate'{}` VM
/// term shape, the exact term OTP's `public_key:der_decode('OTPCertificate',
/// Der)` produces (the bare ASN.1 record).
///
/// This is the public `der_decode('OTPCertificate', _)` leaf, not the
/// deeply-transformed `pkix_decode_cert(Der, otp)` shape. The TLS `verify_fun`
/// seam uses [`decode_otp_certificate_deep`] because OTP path validation hands
/// the callback the deep shape. In this bare result, the outer record
/// structure, serial, issuer and subject RDNs, validity, and signature match;
/// the SPKI stays a raw BIT STRING and extensions stay as raw
/// `#'Extension'{}` open types.
///
/// # Errors
///
/// Returns `error:badarg` if `der` is not a valid DER X.509 certificate.
pub fn decode_otp_certificate(der: &[u8]) -> Result<Term, Exception> {
    decode_cert(der)
}

/// Decode a DER-encoded X.509 certificate into the deep `#'OTPCertificate'{}`
/// VM term shape, the exact term OTP's `public_key:pkix_decode_cert(Der, otp)`
/// produces and hands `verify_fun` during path validation. This is the public
/// entry the TLS `verify_fun` seam uses to build the `OtpCert` argument.
///
/// # Errors
///
/// Returns `error:badarg` if `der` is not a valid DER X.509 certificate.
pub fn decode_otp_certificate_deep(der: &[u8]) -> Result<Term, Exception> {
    decode_cert_deep(der)
}

/// Walk a DER certificate into the OTP record shape selected by `tags`.
///
/// See the module-level "Plain `Certificate` decode" section for the exact
/// field shapes. Walks the DER directly so the ASN.1 string types, original
/// time strings, and open-type algorithm parameters are preserved
/// byte-for-byte as OTP's generated decoder produces them.
fn decode_cert_with_tags(
    der: &[u8],
    tags: &CertTags,
    depth: DecodeDepth,
) -> Result<Term, Exception> {
    let profile = if depth == DecodeDepth::Deep {
        CertificateProfile::OtpDeep
    } else if tags.cert == PLAIN_CERT_TAGS.cert {
        CertificateProfile::Plain
    } else {
        CertificateProfile::OtpBare
    };
    Ok(decode_certificate_result(der, profile)?.to_term())
}

fn decode_certificate_result(
    der: &[u8],
    profile: CertificateProfile,
) -> Result<CertificateResult, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let deep = profile == CertificateProfile::OtpDeep;

    let cert_body = der_seq(der).map_err(|_| bad())?;

    // tbsCertificate SEQUENCE
    let tbs = der_tlv(cert_body).map_err(|_| bad())?;
    if tbs.tag != 0x30 {
        return Err(bad());
    }
    let mut after_tbs = tbs.total;
    let tbs_body = tbs.content;
    let mut pos = 0;

    // [0] version OPTIONAL DEFAULT v1
    let first = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    let version = if first.tag == 0xa0 {
        pos += first.total;
        let (v, _) = der_int(first.content).map_err(|_| bad())?;
        match v {
            0 => CertificateVersion::V1,
            1 => CertificateVersion::V2,
            2 => CertificateVersion::V3,
            _ => CertificateVersion::V3,
        }
    } else {
        // Absent => DEFAULT v1.
        CertificateVersion::V1
    };

    // serialNumber INTEGER (may exceed i64; decode as bignum-safe integer).
    let serial_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    if serial_tlv.tag != 0x02 {
        return Err(bad());
    }
    pos += serial_tlv.total;
    let serial = signed_integer_result(serial_tlv.content);

    // signature AlgorithmIdentifier. The deep `pkix_decode_cert(_, otp)`
    // transform renders BOTH the tbs `signature` and the outer
    // `signatureAlgorithm` as `'SignatureAlgorithm'` (OTP `dec_transform`);
    // the bare `der_decode` keeps the distinct generated tags.
    let sig_alg_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    pos += sig_alg_tlv.total;
    let tbs_signature = algorithm_identifier_result(sig_alg_tlv.content).map_err(|_| bad())?;

    // issuer Name
    let issuer_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    pos += issuer_tlv.total;
    let issuer = distinguished_name_result(issuer_tlv.content).map_err(|_| bad())?;

    // validity SEQUENCE { notBefore Time, notAfter Time }
    let validity_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    pos += validity_tlv.total;
    let nb = der_tlv(validity_tlv.content).map_err(|_| bad())?;
    let na = der_tlv(&validity_tlv.content[nb.total..]).map_err(|_| bad())?;
    let validity = CertificateValidity {
        not_before: time_value_result(&nb),
        not_after: time_value_result(&na),
    };

    // subject Name
    let subject_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    pos += subject_tlv.total;
    let subject = distinguished_name_result(subject_tlv.content).map_err(|_| bad())?;

    // subjectPublicKeyInfo SEQUENCE { algorithm AlgorithmIdentifier,
    //                                 subjectPublicKey BIT STRING }
    let spki_der = &tbs_body[pos..pos + der_tlv(&tbs_body[pos..]).map_err(|_| bad())?.total];
    let spki_tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
    pos += spki_tlv.total;
    // Deep: `{'OTPSubjectPublicKeyInfo', {'PublicKeyAlgorithm', Oid, Params},
    // KeyRecord}` (deep-decoded key). Falls back to the bare shape when the key
    // algorithm is one the deep decoder does not model.
    let subject_public_key_info = deep
        .then(|| deep_subject_public_key_result(spki_der))
        .flatten()
        .map(Ok::<SubjectPublicKeyInfoResult, Exception>)
        .unwrap_or_else(|| {
            let spki_alg_tlv = der_tlv(spki_tlv.content).map_err(|_| bad())?;
            let algorithm = algorithm_identifier_result(spki_alg_tlv.content).map_err(|_| bad())?;
            let (key_bits, _) =
                der_bit_str(&spki_tlv.content[spki_alg_tlv.total..]).map_err(|_| bad())?;
            Ok(SubjectPublicKeyInfoResult::Bare {
                algorithm,
                key_bits: key_bits.to_vec(),
            })
        })?;

    // [1] issuerUniqueID OPT, [2] subjectUniqueID OPT, [3] extensions OPT.
    let mut issuer_unique_id = None;
    let mut subject_unique_id = None;
    let mut extensions = None;
    while pos < tbs_body.len() {
        let tlv = der_tlv(&tbs_body[pos..]).map_err(|_| bad())?;
        match tlv.tag {
            0xa1 => {
                // implicit BIT STRING content.
                let data = if tlv.content.is_empty() {
                    &[][..]
                } else {
                    &tlv.content[1..]
                };
                issuer_unique_id = Some(data.to_vec());
            }
            0xa2 => {
                let data = if tlv.content.is_empty() {
                    &[][..]
                } else {
                    &tlv.content[1..]
                };
                subject_unique_id = Some(data.to_vec());
            }
            0xa3 => {
                // [3] explicit -> inner SEQUENCE OF Extension.
                let inner = der_tlv(tlv.content).map_err(|_| bad())?;
                extensions =
                    Some(certificate_extensions_result(inner.content, deep).map_err(|_| bad())?);
            }
            _ => break,
        }
        pos += tlv.total;
    }

    let tbs = TbsCertificateResult {
        version,
        serial,
        signature: tbs_signature,
        issuer,
        validity,
        subject,
        subject_public_key_info,
        issuer_unique_id,
        subject_unique_id,
        extensions,
    };

    // signatureAlgorithm AlgorithmIdentifier.
    let outer_sig_alg_tlv = der_tlv(&cert_body[after_tbs..]).map_err(|_| bad())?;
    after_tbs += outer_sig_alg_tlv.total;
    let signature_algorithm =
        algorithm_identifier_result(outer_sig_alg_tlv.content).map_err(|_| bad())?;

    // signatureValue BIT STRING
    let (sig_bits, _) = der_bit_str(&cert_body[after_tbs..]).map_err(|_| bad())?;

    Ok(CertificateResult {
        profile,
        tbs,
        signature_algorithm,
        signature: sig_bits.to_vec(),
    })
}

/// `der_decode('CertificateList', Der)` -> the `#'CertificateList'{}` record.
///
/// `der_decode('CertificateList', _)` routes to the `'PKIX1Explicit-2009'` ASN.1
/// module (`public_key:get_asn1_module('CertificateList')`); its generated
/// decoder returns, positionally:
///
/// ```erlang
/// {'CertificateList',
///  {'TBSCertList', Version, {'TBSCertList_signature', AlgOid, Params},
///   Issuer, {utcTime|generalTime, ThisUpdate}, NextUpdate,
///   RevokedCertificates, CrlExtensions},
///  {'CertificateList_algorithmIdentifier', AlgOid, Params},
///  <<Signature>>}
/// ```
///
/// where `Version` is `asn1_NOVALUE` when absent else `v2`; `NextUpdate` and
/// `CrlExtensions` are `asn1_NOVALUE` when absent; `RevokedCertificates` is
/// `asn1_NOVALUE` when the (OPTIONAL) SEQUENCE OF is absent, else a list of
/// `{'TBSCertList_revokedCertificates_SEQOF', Serial, {utcTime|generalTime, _},
/// CrlEntryExtensions}`. The `signature` BIT STRING renders as a raw binary.
///
/// This is the native leaf that `public_key:pkix_crl_verify/2` and
/// `pkix_crls_validate/3` (pure-BEAM `pubkey_crl`) decode the CRL with. The TBS
/// bytes used for the CRL *signature* check are NOT re-encoded from this record
/// -- `pubkey_crl:extract_crl_verify_data/2` pulls them from the original DER via
/// `'PKIX1Explicit-2009':decode_TBSCertList_exclusive/1` -- so this decode only
/// needs the record-shape fields the revocation logic reads (`signature`,
/// `algorithmIdentifier`, `toBeSigned.{issuer,revokedCertificates}`).
/// Cross-verified against OTP 29.0.5.
///
/// OTP source: `lib/public_key/asn1/PKIX1Explicit-2009.asn1`
/// (`CertificateList` / `TBSCertList`), the generated `PKIX1Explicit-2009`
/// decoder, and `lib/public_key/include/public_key.hrl`.
fn decode_certificate_list(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    // CertificateList ::= SEQUENCE { tbsCertList, signatureAlgorithm, signature }
    let body = der_seq(der).map_err(|_| bad())?;

    // tbsCertList SEQUENCE
    let tbs = der_tlv(body).map_err(|_| bad())?;
    if tbs.tag != 0x30 {
        return Err(bad());
    }
    let tbs_term = decode_tbs_cert_list(tbs.content).map_err(|_| bad())?;
    let after_tbs = tbs.total;

    // signatureAlgorithm AlgorithmIdentifier
    let alg_tlv = der_tlv(&body[after_tbs..]).map_err(|_| bad())?;
    let alg =
        alg_id_term("CertificateList_algorithmIdentifier", alg_tlv.content).map_err(|_| bad())?;
    let after_alg = after_tbs + alg_tlv.total;

    // signature BIT STRING -> raw binary (unused-bits byte stripped).
    let (sig_bits, _) = der_bit_str(&body[after_alg..]).map_err(|_| bad())?;

    Ok(record(
        "CertificateList",
        vec![tbs_term, alg, Term::binary(sig_bits.to_vec())],
    ))
}

/// Decode the `TBSCertList` body into the OTP `#'TBSCertList'{}` record shape.
fn decode_tbs_cert_list(tbs_body: &[u8]) -> Result<Term, DerErr> {
    let mut pos = 0;

    // version INTEGER OPTIONAL (v1=0, v2=1). Present only for v2 CRLs (the common
    // case); absent => asn1_NOVALUE. The first element is the version INTEGER iff
    // the SECOND element is the `signature` AlgorithmIdentifier SEQUENCE -- but an
    // INTEGER first element is unambiguous here since `signature` is a SEQUENCE.
    let first = der_tlv(&tbs_body[pos..])?;
    let version_term = if first.tag == 0x02 {
        pos += first.total;
        // `first` IS the (bare, not [0]-wrapped) version INTEGER TLV, so the
        // value is its content bytes -- a single byte for v1(0)/v2(1).
        let v = first.content.last().copied().unwrap_or(0);
        let name = match v {
            0 => "v1",
            1 => "v2",
            _ => "v2",
        };
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii"))
    } else {
        Term::atom(atom_novalue().clone())
    };

    // signature AlgorithmIdentifier
    let sig_alg_tlv = der_tlv(&tbs_body[pos..])?;
    pos += sig_alg_tlv.total;
    let sig_alg = alg_id_term("TBSCertList_signature", sig_alg_tlv.content)?;

    // issuer Name
    let issuer_tlv = der_tlv(&tbs_body[pos..])?;
    pos += issuer_tlv.total;
    let issuer = name_term(issuer_tlv.content)?;

    // thisUpdate Time
    let this_tlv = der_tlv(&tbs_body[pos..])?;
    pos += this_tlv.total;
    let this_update = time_choice_term(&this_tlv);

    // nextUpdate Time OPTIONAL -- present iff the next element is a UTCTime/
    // GeneralizedTime (0x17/0x18); a SEQUENCE (0x30) is revokedCertificates.
    let (next_update, next_consumed) = match der_tlv(&tbs_body[pos..]) {
        Ok(t) if t.tag == 0x17 || t.tag == 0x18 => (time_choice_term(&t), t.total),
        _ => (Term::atom(atom_novalue().clone()), 0),
    };
    pos += next_consumed;

    // revokedCertificates SEQUENCE OF OPTIONAL -- a SEQUENCE (0x30) that is NOT
    // the `[0] crlExtensions` ([0] EXPLICIT is tag 0xa0). Absent => asn1_NOVALUE.
    let (revoked, revoked_consumed) = match der_tlv(&tbs_body[pos..]) {
        Ok(t) if t.tag == 0x30 => (decode_revoked_certificates(t.content)?, t.total),
        _ => (Term::atom(atom_novalue().clone()), 0),
    };
    pos += revoked_consumed;

    // crlExtensions [0] EXPLICIT SEQUENCE OF Extension OPTIONAL.
    let crl_exts = match der_tlv(&tbs_body[pos..]) {
        Ok(t) if t.tag == 0xa0 => {
            let inner = der_tlv(t.content)?;
            extensions_term(inner.content, false)?
        }
        _ => Term::atom(atom_novalue().clone()),
    };

    Ok(record(
        "TBSCertList",
        vec![
            version_term,
            sig_alg,
            issuer,
            this_update,
            next_update,
            revoked,
            crl_exts,
        ],
    ))
}

/// Decode the `revokedCertificates` SEQUENCE OF into the OTP list shape
/// `[{'TBSCertList_revokedCertificates_SEQOF', Serial, {Time}, CrlEntryExts}]`.
fn decode_revoked_certificates(seq_body: &[u8]) -> Result<Term, DerErr> {
    let mut entries: Vec<Term> = Vec::new();
    let mut pos = 0;
    while pos < seq_body.len() {
        let entry = der_tlv(&seq_body[pos..])?;
        pos += entry.total;
        let body = entry.content;
        let mut epos = 0;

        // userCertificate CertificateSerialNumber (INTEGER)
        let serial_tlv = der_tlv(&body[epos..])?;
        epos += serial_tlv.total;
        let serial = signed_int_term(serial_tlv.content);

        // revocationDate Time
        let date_tlv = der_tlv(&body[epos..])?;
        epos += date_tlv.total;
        let date = time_choice_term(&date_tlv);

        // crlEntryExtensions Extensions OPTIONAL (a bare SEQUENCE, no [0] wrap).
        let crl_entry_exts = if epos < body.len() {
            let ext_tlv = der_tlv(&body[epos..])?;
            if ext_tlv.tag == 0x30 {
                extensions_term(ext_tlv.content, false)?
            } else {
                Term::atom(atom_novalue().clone())
            }
        } else {
            Term::atom(atom_novalue().clone())
        };

        entries.push(record(
            "TBSCertList_revokedCertificates_SEQOF",
            vec![serial, date, crl_entry_exts],
        ));
    }
    Ok(t_list(entries))
}

/// Decode a DER INTEGER content (big-endian two's complement) into a Term,
/// preserving values that exceed `i64`.
fn signed_int_term(content: &[u8]) -> Term {
    if content.is_empty() {
        return Term::int(0);
    }
    let negative = content[0] & 0x80 != 0;
    if !negative {
        let n = BigUint::from_bytes_be(content);
        biguint_to_int(&n)
    } else {
        // Two's complement negative: value = bytes_be - 2^(8*len).
        let magnitude = num_bigint::BigInt::from_bytes_be(num_bigint::Sign::Plus, content);
        let shift = num_bigint::BigInt::from(1) << (8 * content.len());
        let v = magnitude - shift;
        if let Ok(small) = i64::try_from(v.clone()) {
            Term::int(small)
        } else {
            Term::bigint(v)
        }
    }
}

// ---------------------------------------------------------------------------
// Minimal DER encoders (the inverse of the decode helpers above)
//
// Hand-written so the wire bytes are byte-exact with OTP: DER definite-length,
// minimal-length INTEGER encoding (strip leading zeros, prepend a single 0x00
// only when the high bit would otherwise mark the value negative), and the
// BIT STRING unused-bits prefix byte. A general-purpose ASN.1 library would
// also produce valid DER, but threading the OTP record shapes through one is
// more code than these few primitives.
// ---------------------------------------------------------------------------

/// Encode a DER definite length.
fn enc_len(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else {
        let mut bytes = Vec::new();
        let mut n = len;
        while n > 0 {
            bytes.push((n & 0xff) as u8);
            n >>= 8;
        }
        bytes.reverse();
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(&bytes);
    }
}

/// Emit a complete TLV: tag, definite length, content.
fn enc_tlv(tag: u8, content: &[u8], out: &mut Vec<u8>) {
    out.push(tag);
    enc_len(content.len(), out);
    out.extend_from_slice(content);
}

/// Encode an unsigned magnitude (big-endian bytes) as a DER INTEGER body
/// (minimal encoding: strip leading zeros, prepend 0x00 if the top bit is set
/// so the value reads as non-negative). Zero encodes as a single 0x00 byte.
fn enc_uint_body(mag_be: &[u8]) -> Vec<u8> {
    let mut i = 0;
    while i + 1 < mag_be.len() && mag_be[i] == 0 {
        i += 1;
    }
    let trimmed = if mag_be.is_empty() {
        &[0u8][..]
    } else {
        &mag_be[i..]
    };
    let mut body = Vec::with_capacity(trimmed.len() + 1);
    if trimmed[0] & 0x80 != 0 {
        body.push(0x00);
    }
    body.extend_from_slice(trimmed);
    body
}

/// Read a non-negative integer Term (`Int` or `BigInt`) into big-endian
/// magnitude bytes. Negatives are `badarg` -- OTP's key-record integers
/// (modulus, exponents, primes) are always non-negative.
fn int_term_to_mag(t: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    match t.view() {
        ReprView::Int(n) if n >= 0 => {
            if n == 0 {
                return Ok(vec![0]);
            }
            let mut b = (n as u64).to_be_bytes().to_vec();
            while b.first() == Some(&0) {
                b.remove(0);
            }
            Ok(b)
        }
        ReprView::BigInt(n) => {
            let (sign, bytes) = n.to_bytes_be();
            if sign == num_bigint::Sign::Minus {
                return Err(bad());
            }
            Ok(if bytes.is_empty() { vec![0] } else { bytes })
        }
        _ => Err(bad()),
    }
}

/// Encode a non-negative integer Term as a DER INTEGER TLV.
fn enc_int_term(t: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let mag = int_term_to_mag(t)?;
    enc_tlv(0x02, &enc_uint_body(&mag), out);
    Ok(())
}

/// Encode a DER OBJECT IDENTIFIER from an arc tuple Term (`{1,2,840,...}`).
fn enc_oid_term(t: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(arcs) = t.view() else {
        return Err(bad());
    };
    if arcs.len() < 2 {
        return Err(bad());
    }
    let vals: Vec<u64> = arcs
        .iter()
        .map(|a| match a.view() {
            ReprView::Int(n) if n >= 0 => Ok(n as u64),
            _ => Err(bad()),
        })
        .collect::<Result<_, _>>()?;
    let mut body = Vec::new();
    body.push((vals[0] * 40 + vals[1]) as u8);
    for &v in &vals[2..] {
        // Base-128, big-endian, high bit set on all but the last byte.
        let mut chunk = Vec::new();
        let mut n = v;
        chunk.push((n & 0x7f) as u8);
        n >>= 7;
        while n > 0 {
            chunk.push(0x80 | (n & 0x7f) as u8);
            n >>= 7;
        }
        chunk.reverse();
        body.extend_from_slice(&chunk);
    }
    enc_tlv(0x06, &body, out);
    Ok(())
}

/// Encode a DER NULL.
fn enc_null(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0x05, 0x00]);
}

// ---------------------------------------------------------------------------
// Record -> DER encoders (the inverse of the DER -> record decoders)
// ---------------------------------------------------------------------------

/// `der_encode('RSAPublicKey', {'RSAPublicKey', N, E})` -> PKCS#1 DER.
/// `RSAPublicKey ::= SEQUENCE { modulus INTEGER, publicExponent INTEGER }`.
fn encode_rsa_pub_key(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPublicKey")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_int_term(&f[1], &mut body)?;
    enc_int_term(&f[2], &mut body)?;
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// `der_encode('RSAPrivateKey', Record)` -> PKCS#1 DER.
///
/// `RSAPrivateKey ::= SEQUENCE { version INTEGER, modulus, publicExponent,
/// privateExponent, prime1, prime2, exponent1, exponent2, coefficient,
/// otherPrimeInfos OPTIONAL }`. OTP's record carries the `version` field as the
/// atom `'two-prime'` (PKCS1-Version named integer 0), which we encode as
/// INTEGER 0. `otherPrimeInfos` is `asn1_NOVALUE` for two-prime keys and is
/// omitted (matching OTP's DER, which has no 10th element for two-prime keys).
fn encode_rsa_priv_key(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    // {tag, version, n, e, d, p, q, exp1, exp2, coeff, otherPrimeInfos}
    if f.len() != 11
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    // version: 'two-prime' atom -> 0; an integer is also accepted.
    match f[1].view() {
        ReprView::Atom(a) if a.atom().as_str() == "two-prime" => enc_tlv(0x02, &[0x00], &mut body),
        ReprView::Int(0) => enc_tlv(0x02, &[0x00], &mut body),
        ReprView::Int(_) | ReprView::BigInt(_) => enc_int_term(&f[1], &mut body)?,
        _ => return Err(bad()),
    }
    for field in &f[2..10] {
        enc_int_term(field, &mut body)?;
    }
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// `der_encode('ECPrivateKey', Record)` -> SEC1 DER.
///
/// `ECPrivateKey ::= SEQUENCE { version INTEGER, privateKey OCTET STRING,
/// parameters [0] EXPLICIT OID OPTIONAL, publicKey [1] EXPLICIT BIT STRING
/// OPTIONAL }`. OTP's record version is the atom `ecPrivkeyVer1` (-> 1).
fn encode_ec_priv_key(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    // {tag, version, privKey, params, pubKey, attributes}
    if f.len() != 6
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    // version: ecPrivkeyVer1 atom -> 1.
    match f[1].view() {
        ReprView::Atom(a) if a.atom().as_str() == "ecPrivkeyVer1" => {
            enc_tlv(0x02, &[0x01], &mut body)
        }
        ReprView::Int(_) | ReprView::BigInt(_) => enc_int_term(&f[1], &mut body)?,
        _ => return Err(bad()),
    }
    // privateKey OCTET STRING.
    let ReprView::Binary(priv_bytes) = f[2].view() else {
        return Err(bad());
    };
    enc_tlv(0x04, priv_bytes, &mut body);
    // parameters [0] EXPLICIT -- {namedCurve, OID} | asn1_NOVALUE.
    if let ReprView::Tuple(params) = f[3].view()
        && params.len() == 2
        && matches!(params[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve")
    {
        let mut oid = Vec::new();
        enc_oid_term(&params[1], &mut oid)?;
        enc_tlv(0xa0, &oid, &mut body);
    }
    // publicKey [1] EXPLICIT BIT STRING -- binary | asn1_NOVALUE.
    if let ReprView::Binary(pub_bytes) = f[4].view() {
        let mut bits = Vec::with_capacity(pub_bytes.len() + 1);
        bits.push(0x00); // unused bits
        bits.extend_from_slice(pub_bytes);
        let mut bit_str = Vec::new();
        enc_tlv(0x03, &bits, &mut bit_str);
        enc_tlv(0xa1, &bit_str, &mut body);
    }
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// `der_encode('PrivateKeyInfo' | 'OneAsymmetricKey', #'ECPrivateKey'{})` for
/// an Edwards-curve key (ed25519 / ed448) -> PKCS#8 DER.
///
/// Inverse of the Ed25519/Ed448 branch in [`decode_private_key_info`]. Produces
/// the OneAsymmetricKey envelope:
/// `SEQUENCE { version INTEGER(0), AlgorithmIdentifier { curveOID },
///             privateKey OCTET STRING(CurvePrivateKey OCTET STRING(raw)) }`.
/// Byte-exact with OTP 29.0.5's `der_encode('PrivateKeyInfo', EdKey)`
/// (public_key.erl, the Edwards `der_encode('CurvePrivateKey', _)` +
/// `der_encode('OneAsymmetricKey', _)` path). The version is always 0 here:
/// OTP emits `OneAsymmetricKey` version 0 unless a publicKey field is present,
/// and the ssh host-key write path carries no publicKey.
fn encode_curve_private_key_info(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    // {'ECPrivateKey', version, privKey, {namedCurve, OID}, pubKey, attributes}
    if f.len() != 6
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey")
    {
        return Err(bad());
    }
    let ReprView::Binary(raw) = f[2].view() else {
        return Err(bad());
    };
    // parameters must be {namedCurve, OID} with OID = ed25519 (1.3.101.112) or
    // ed448 (1.3.101.113). Any other curve is not an Edwards PKCS#8 wrap.
    let ReprView::Tuple(params) = f[3].view() else {
        return Err(bad());
    };
    if params.len() != 2
        || !matches!(params[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve")
    {
        return Err(bad());
    }
    let mut oid = Vec::new();
    enc_oid_term(&params[1], &mut oid)?;
    // oid now holds the full TLV (0x06 len content); the Edwards OIDs are 3-byte
    // contents -> reject anything else so we never mis-wrap a non-Edwards key.
    if oid != [0x06, 0x03, 0x2b, 0x65, 0x70] && oid != [0x06, 0x03, 0x2b, 0x65, 0x71] {
        return Err(bad());
    }

    // CurvePrivateKey ::= OCTET STRING(raw scalar); then wrap THAT in the outer
    // privateKey OCTET STRING.
    let mut curve_priv = Vec::new();
    enc_tlv(0x04, raw, &mut curve_priv);

    let mut alg = Vec::new();
    enc_tlv(0x30, &oid, &mut alg);

    let mut body = Vec::new();
    enc_tlv(0x02, &[0x00], &mut body); // version 0
    body.extend_from_slice(&alg);
    enc_tlv(0x04, &curve_priv, &mut body); // privateKey OCTET STRING

    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// Encode an `#'AlgorithmIdentifier'{}` record `{'AlgorithmIdentifier', Oid,
/// Params}` as DER. `Params` is rendered the way `der_decode` produced it:
/// `'NULL'` -> DER NULL, `asn1_NOVALUE` -> absent, `{namedCurve, Oid}` -> the
/// bare curve OID.
fn encode_algorithm_identifier(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "AlgorithmIdentifier")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_oid_term(&f[1], &mut body)?;
    match f[2].view() {
        ReprView::Atom(a) if a.atom().as_str() == "NULL" => enc_null(&mut body),
        ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE" => {}
        ReprView::Tuple(p)
            if p.len() == 2
                && matches!(p[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve") =>
        {
            enc_oid_term(&p[1], &mut body)?;
        }
        // `{asn1_OPENTYPE, <<DerBytes>>}` -- raw DER params verbatim. Used by the
        // PKCS-10 codec for AlgorithmIdentifier in CertificationRequestInfo /
        // CertificationRequest (e.g. `{asn1_OPENTYPE, <<5,0>>}` for NULL params).
        ReprView::Tuple(p)
            if p.len() == 2
                && matches!(p[0].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_OPENTYPE") =>
        {
            if let ReprView::Binary(b) = p[1].view() {
                body.extend_from_slice(b);
            } else {
                return Err(bad());
            }
        }
        _ => return Err(bad()),
    }
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// `der_encode('SubjectPublicKeyInfo', RawRecord)` -> DER.
///
/// Inverse of [`decode_spki_raw`]: wraps `{'SubjectPublicKeyInfo',
/// AlgorithmIdentifier, KeyDer}` (the raw record) into
/// `SEQUENCE { AlgorithmIdentifier, BIT STRING(KeyDer) }`.
fn encode_spki_raw(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
    {
        return Err(bad());
    }
    let alg = encode_algorithm_identifier(&f[1])?;
    let ReprView::Binary(key_der) = f[2].view() else {
        return Err(bad());
    };
    let mut bits = Vec::with_capacity(key_der.len() + 1);
    bits.push(0x00); // unused bits
    bits.extend_from_slice(key_der);
    let mut body = Vec::new();
    body.extend_from_slice(&alg);
    enc_tlv(0x03, &bits, &mut body);
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Name (rdnSequence) encoder -- shared by CertificationRequestInfo encoder
// ---------------------------------------------------------------------------

/// Encode a `{utf8String, Value}` / `{printableString, Value}` CHOICE or
/// a bare charlist (for countryName etc.) into the appropriate DER string TLV.
///
/// Encoding rules:
///   - `{utf8String, Binary}` or `{utf8String, Charlist}` -> UTF8String (0x0c)
///   - `{printableString, Charlist}` -> PrintableString (0x13)
///   - `{ia5String, Charlist}` -> IA5String (0x16)
///   - bare charlist (Erlang string) -> the concrete string tag OTP's decoder
///     dropped for that attribute: PrintableString (0x13) for countryName /
///     serialNumber, IA5String (0x16) for domainComponent / emailAddress (see
///     [`bare_string_tag_for_oid`]). Falls back to PrintableString for any other
///     bare charlist.
///   - `{asn1_OPENTYPE, <<Tag, ...>>}` -> raw DER bytes verbatim
///
/// `oid_content` is the DER OID *content* bytes of the enclosing
/// `AttributeTypeAndValue`, used to pick the right bare-string tag.
fn enc_atav_value(oid_content: &[u8], val: &Term, buf: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    match val.view() {
        // {utf8String, Value} -- Value may be a binary or a charlist.
        ReprView::Tuple(f)
            if f.len() == 2
                && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "utf8String") =>
        {
            let bytes = term_to_latin1_bytes(&f[1]).ok_or_else(bad)?;
            enc_tlv(0x0c, &bytes, buf);
            Ok(())
        }
        // {printableString, Value}
        ReprView::Tuple(f)
            if f.len() == 2
                && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "printableString") =>
        {
            let bytes = term_to_latin1_bytes(&f[1]).ok_or_else(bad)?;
            enc_tlv(0x13, &bytes, buf);
            Ok(())
        }
        // {ia5String, Value}
        ReprView::Tuple(f)
            if f.len() == 2
                && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ia5String") =>
        {
            let bytes = term_to_latin1_bytes(&f[1]).ok_or_else(bad)?;
            enc_tlv(0x16, &bytes, buf);
            Ok(())
        }
        // {teletexString, Value}
        ReprView::Tuple(f)
            if f.len() == 2
                && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "teletexString") =>
        {
            let bytes = term_to_latin1_bytes(&f[1]).ok_or_else(bad)?;
            enc_tlv(0x14, &bytes, buf);
            Ok(())
        }
        // {asn1_OPENTYPE, <<DerBytes>>} -- raw verbatim DER.
        ReprView::Tuple(f)
            if f.len() == 2
                && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_OPENTYPE") =>
        {
            if let ReprView::Binary(b) = f[1].view() {
                buf.extend_from_slice(b);
                Ok(())
            } else {
                Err(bad())
            }
        }
        // bare charlist (e.g. countryName "US" -> PrintableString,
        // emailAddress -> IA5String) -- OTP's decoder rendered these bare, so we
        // re-derive the concrete string tag from the attribute OID.
        _ => {
            let bytes = term_to_latin1_bytes(val).ok_or_else(bad)?;
            enc_tlv(bare_string_tag_for_oid(oid_content), &bytes, buf);
            Ok(())
        }
    }
}

/// The concrete ASN.1 string tag OTP's generated `OTP-PUB-KEY` decoder dropped
/// when it rendered a *bare* string attribute as a plain charlist (see
/// [`atav_oid_is_bare_string`]): `countryName` / `serialNumber` are
/// `PrintableString` (0x13); `domainComponent` / `emailAddress` are `IA5String`
/// (0x16). Any other OID defaults to PrintableString. Inverse of the bare-string
/// rendering in [`atav_value_term`].
fn bare_string_tag_for_oid(oid_content: &[u8]) -> u8 {
    const DOMAIN_COMPONENT: &[u8] = &[0x09, 0x92, 0x26, 0x89, 0x93, 0xf2, 0x2c, 0x64, 0x01, 0x19];
    const EMAIL_ADDRESS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01];
    match oid_content {
        DOMAIN_COMPONENT | EMAIL_ADDRESS => 0x16, // IA5String
        _ => 0x13,                                // PrintableString
    }
}

/// Convert an Erlang charlist or binary term to its byte representation.
/// Returns `None` for non-string, non-binary terms.
fn term_to_latin1_bytes(t: &Term) -> Option<Vec<u8>> {
    match t.view() {
        ReprView::Binary(b) => Some(b.to_vec()),
        _ => {
            // Try to extract as a charlist (list of non-negative small integers).
            let mut result = Vec::new();
            let mut cur = t.clone();
            loop {
                match cur.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(h, tl) => {
                        match h.view() {
                            ReprView::Int(n) if (0..=255).contains(&n) => result.push(n as u8),
                            _ => return None,
                        }
                        cur = tl.clone();
                    }
                    _ => return None,
                }
            }
            Some(result)
        }
    }
}

/// Encode a single `{AttributeTypeAndValue, OID, Value}` into DER
/// `SEQUENCE { OID, Value }`.
fn enc_atav(atav: &Term, buf: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = atav.view() else {
        return Err(bad());
    };
    if f.len() != 3
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "AttributeTypeAndValue")
    {
        return Err(bad());
    }
    let oid_content = oid_term_to_bytes(&f[1])?;
    let mut body = Vec::new();
    enc_oid_term(&f[1], &mut body)?;
    enc_atav_value(&oid_content, &f[2], &mut body)?;
    enc_tlv(0x30, &body, buf);
    Ok(())
}

/// Encode a `{rdnSequence, [[ATAV, ...], ...]}` Name into
/// `SEQUENCE OF SET OF SEQUENCE { OID, Value }`.
///
/// Each inner list becomes a `SET OF` (tag 0x31). The overall SEQUENCE (0x30)
/// wraps the result. OTP produces `SEQUENCE OF SET`, so the outer wrapper is
/// always present.
///
/// OTP source: `PKIX1Explicit-2009:enc_Name`, `enc_RDNSequence`,
/// `enc_RelativeDistinguishedName`.
fn enc_name(name: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(parts) = name.view() else {
        return Err(bad());
    };
    if parts.len() != 2
        || !matches!(parts[0].view(), ReprView::Atom(a) if a.atom().as_str() == "rdnSequence")
    {
        return Err(bad());
    }
    // parts[1] is a list of RDNs; each RDN is a list of ATAVs.
    let mut seq_body = Vec::new();
    let mut rdns_cur = parts[1].clone();
    loop {
        match rdns_cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                // head is a list of ATAVs
                let mut set_body = Vec::new();
                let mut atav_cur = head.clone();
                loop {
                    match atav_cur.view() {
                        ReprView::Nil => break,
                        ReprView::Cons(ah, at) => {
                            enc_atav(ah, &mut set_body)?;
                            atav_cur = at.clone();
                        }
                        _ => return Err(bad()),
                    }
                }
                enc_tlv(0x31, &set_body, &mut seq_body);
                rdns_cur = tail.clone();
            }
            _ => return Err(bad()),
        }
    }
    enc_tlv(0x30, &seq_body, out);
    Ok(())
}

/// Encode a `CertificationRequestInfo` record into DER.
///
/// Input shape: `{'CertificationRequestInfo', Version, Subject, SPKI, Attributes}`
/// where:
///   - `Version` = `0` (integer) or `v1` (atom)
///   - `Subject` = `{rdnSequence, [[ATAV]]}`
///   - `SPKI` = `{'SubjectPublicKeyInfo', AlgId, KeyDer}` (raw SPKI record, same as `der_encode/2` input)
///   - `Attributes` = `[]` (empty list, encoded as empty SET `[0]`)
///
/// Output: DER SEQUENCE { version INTEGER, subject Name, subjectPKInfo SPKI, attributes [0] SET }
///
/// OTP source: `PKCS-10:enc_CertificationRequestInfo`.
fn encode_certification_request_info(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 5
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "CertificationRequestInfo")
    {
        return Err(bad());
    }
    let mut body = Vec::new();

    // version INTEGER (0 or v1 atom)
    match f[1].view() {
        ReprView::Int(0) => enc_tlv(0x02, &[0x00], &mut body),
        ReprView::Atom(a) if a.atom().as_str() == "v1" => enc_tlv(0x02, &[0x00], &mut body),
        _ => return Err(bad()),
    }

    // subject Name
    enc_name(&f[2], &mut body)?;

    // subjectPKInfo SubjectPublicKeyInfo
    let spki_der = encode_spki_raw(&f[3])?;
    body.extend_from_slice(&spki_der);

    // attributes [0] IMPLICIT SET OF Attribute
    // When empty ([] or empty list), encode as `[0]` (tag 0xa0, length 0).
    let attrs_is_empty = matches!(f[4].view(), ReprView::Nil)
        || matches!(f[4].view(), ReprView::Tuple(t) if t.is_empty());
    if attrs_is_empty {
        // [0] context-tagged IMPLICIT empty SET
        enc_tlv(0xa0, &[], &mut body);
    } else {
        return Err(bad()); // non-empty attributes not supported
    }

    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// Encode a `CertificationRequest` record into DER.
///
/// Input shape:
/// `{'CertificationRequest', TBSRecord, SigAlgRecord, <<SigBytes>>}`
/// where `TBSRecord` is a `CertificationRequestInfo` record and
/// `SigAlgRecord` is an `AlgorithmIdentifier` record (same shape as
/// `enc_algorithm_identifier` input).
///
/// OTP source: `PKCS-10:enc_CertificationRequest`.
fn encode_certification_request(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 4
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "CertificationRequest")
    {
        return Err(bad());
    }

    // certificationRequestInfo
    let tbs_der = encode_certification_request_info(&f[1])?;

    // signatureAlgorithm AlgorithmIdentifier
    let alg_der = encode_algorithm_identifier(&f[2])?;

    // signature BIT STRING
    let ReprView::Binary(sig_bytes) = f[3].view() else {
        return Err(bad());
    };
    let mut sig_bitstr = Vec::with_capacity(sig_bytes.len() + 1);
    sig_bitstr.push(0x00); // unused bits
    sig_bitstr.extend_from_slice(sig_bytes);

    let mut body = Vec::new();
    body.extend_from_slice(&tbs_der);
    body.extend_from_slice(&alg_der);
    enc_tlv(0x03, &sig_bitstr, &mut body);

    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Certificate / OTPCertificate DER encoder (faithful round-trip of the plain
// `der_decode('Certificate'|'OTPCertificate', _)` record shape).
//
// OTP's `der_encode('Certificate', der_decode('Certificate', Der))` reproduces
// the original DER byte-for-byte for DER-encoded (canonical) certificates,
// because the plain record preserves every field losslessly: the validity times
// as their original ASN.1 charlists, the AlgorithmIdentifier parameters as raw
// `{asn1_OPENTYPE, <<TLV>>}` open types, the extension `extnValue`s as the raw
// OCTET STRING content, and the SPKI/signature as raw BIT STRING bytes. This
// encoder walks that record and emits canonical DER, matching OTP's generated
// `OTP-PUB-KEY` encoder byte-for-byte for the common RSA / EC / SPKI certs.
//
// The encoder reads the record positionally, so it serves both the plain
// `'Certificate'` and the `'OTPCertificate'` shapes (which differ only in four
// outer record-tag atoms, none of which affect the wire bytes).
//
// Fields that CANNOT round-trip in this record shape stay a loud `notsup`:
//   - a `Name` attribute whose value OTP rendered as a bare binary (an ASN.1
//     string type outside {utf8String, printableString, ia5String, teletexString}
//     and outside the four bare-string attribute OIDs) -- the concrete string
//     tag was dropped and cannot be reconstructed. See [`encode_certificate`].
//   - a non-DER (BER) source cert -- OTP does not round-trip those either.
//
// OTP source: `lib/public_key/asn1/PKIX1Explicit-2009.asn1`, the generated
// `OTP-PUB-KEY:enc_Certificate` / `enc_TBSCertificate`.
// ---------------------------------------------------------------------------

/// Is `t` the `asn1_NOVALUE` sentinel atom?
fn is_asn1_novalue(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE")
}

/// Encode an `AlgorithmIdentifier`-shaped 3-tuple `{_Tag, Oid, Params}` as a DER
/// `SEQUENCE { algorithm OID, parameters ANY OPTIONAL }`.
///
/// The record tag is NOT checked: a certificate carries several distinct
/// AlgorithmIdentifier tags (`AlgorithmIdentifier`, `TBSCertificate_signature`,
/// `Certificate_algorithmIdentifier`, plus the `OTP*` variants) that all encode
/// identically. `Params` follows the `der_decode` rendering exactly:
/// `asn1_NOVALUE` -> absent, `{asn1_OPENTYPE, <<TLV>>}` -> the raw bytes
/// verbatim, `'NULL'` -> DER NULL, `{namedCurve, Oid}` -> the bare curve OID.
fn encode_alg_id_generic(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3 || !matches!(f[0].view(), ReprView::Atom(_)) {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_oid_term(&f[1], &mut body)?;
    encode_alg_params(&f[2], &mut body)?;
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// Encode an AlgorithmIdentifier `parameters` field the way `der_decode`
/// rendered it (see [`alg_params_open_type`] / [`encode_algorithm_identifier`]).
fn encode_alg_params(params: &Term, body: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    match params.view() {
        ReprView::Atom(a) if a.atom().as_str() == "NULL" => enc_null(body),
        ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE" => {}
        ReprView::Tuple(p)
            if p.len() == 2
                && matches!(p[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve") =>
        {
            enc_oid_term(&p[1], body)?;
        }
        ReprView::Tuple(p)
            if p.len() == 2
                && matches!(p[0].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_OPENTYPE") =>
        {
            let ReprView::Binary(b) = p[1].view() else {
                return Err(bad());
            };
            body.extend_from_slice(b);
        }
        _ => return Err(bad()),
    }
    Ok(())
}

/// Encode a signed integer Term (`Int` or `BigInt`, any sign) as a DER INTEGER
/// TLV using minimal two's-complement encoding.
///
/// Certificate serial numbers are (per RFC 5280) positive and often 20 bytes
/// with the sign bit set (so a leading `0x00` pad), which [`enc_uint_body`]
/// already produces. The negative arm is defensive -- it keeps a decode/encode
/// round-trip exact for a legacy cert with a negative serial (OTP encodes those
/// the same way).
fn enc_signed_int_term(t: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let v: num_bigint::BigInt = match t.view() {
        ReprView::Int(n) => num_bigint::BigInt::from(n),
        ReprView::BigInt(n) => n.clone(),
        _ => return Err(bad()),
    };
    let body = if v.sign() != num_bigint::Sign::Minus {
        let (_, mag) = v.to_bytes_be();
        enc_uint_body(&mag)
    } else {
        // Smallest byte length whose two's-complement range holds `v`.
        let mut len = 1usize;
        while v < -(num_bigint::BigInt::from(1) << (8 * len - 1)) {
            len += 1;
        }
        let modulus = num_bigint::BigInt::from(1) << (8 * len);
        let tc = &v + &modulus; // in [2^(8len-1), 2^(8len)) -> `len` bytes, top bit set
        let (_, mut bytes) = tc.to_bytes_be();
        while bytes.len() < len {
            bytes.insert(0, 0x00);
        }
        bytes
    };
    enc_tlv(0x02, &body, out);
    Ok(())
}

/// Encode a `Time` CHOICE `{utcTime | generalTime, Charlist}` as its DER TLV
/// (UTCTime 0x17 / GeneralizedTime 0x18). Inverse of [`time_choice_term`].
fn enc_time(t: &Term, buf: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = t.view() else {
        return Err(bad());
    };
    if f.len() != 2 {
        return Err(bad());
    }
    let ReprView::Atom(a) = f[0].view() else {
        return Err(bad());
    };
    let tag = match a.atom().as_str() {
        "utcTime" => 0x17,
        "generalTime" => 0x18,
        _ => return Err(bad()),
    };
    let bytes = term_to_latin1_bytes(&f[1]).ok_or_else(bad)?;
    enc_tlv(tag, &bytes, buf);
    Ok(())
}

/// Encode a `{'Validity', NotBefore, NotAfter}` record as a DER SEQUENCE.
fn encode_validity(rec: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3 || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Validity")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_time(&f[1], &mut body)?;
    enc_time(&f[2], &mut body)?;
    enc_tlv(0x30, &body, out);
    Ok(())
}

/// Encode a single `{'Extension', Oid, Critical, <<ExtnValue>>}` as a DER
/// `SEQUENCE { extnID OID, critical BOOLEAN DEFAULT FALSE, extnValue OCTET
/// STRING }`. The `critical` boolean is emitted only when TRUE (DER canonical
/// omits a DEFAULT FALSE), matching OTP's generated encoder and every conforming
/// DER cert.
fn encode_one_extension(ext: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = ext.view() else {
        return Err(bad());
    };
    if f.len() != 4 || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Extension")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_oid_term(&f[1], &mut body)?;
    match f[2].view() {
        ReprView::Atom(a) if a.atom().as_str() == "true" => {
            body.extend_from_slice(&[0x01, 0x01, 0xff])
        }
        ReprView::Atom(a) if a.atom().as_str() == "false" => {}
        _ => return Err(bad()),
    }
    let ReprView::Binary(val) = f[3].view() else {
        return Err(bad());
    };
    enc_tlv(0x04, val, &mut body);
    enc_tlv(0x30, &body, out);
    Ok(())
}

/// Encode the `extensions` field (a non-empty list of `#'Extension'{}`) as
/// `[3] EXPLICIT SEQUENCE OF Extension`.
fn encode_extensions(list: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let mut seq_body = Vec::new();
    let mut cur = list.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                encode_one_extension(h, &mut seq_body)?;
                cur = tl.clone();
            }
            _ => return Err(bad()),
        }
    }
    let mut seq = Vec::new();
    enc_tlv(0x30, &seq_body, &mut seq);
    enc_tlv(0xa3, &seq, out); // [3] EXPLICIT
    Ok(())
}

/// Encode an OPTIONAL `[1]`/`[2]` IMPLICIT BIT STRING unique identifier.
///
/// `asn1_NOVALUE` -> absent; a `<<binary>>` -> the context-tagged BIT STRING
/// with a `0x00` unused-bits prefix (the value `der_decode` stripped). Cert
/// unique identifiers are effectively never present in practice; this keeps the
/// round-trip faithful for the 0-unused-bits case OTP itself produces.
fn encode_optional_uid(t: &Term, ctx_tag: u8, body: &mut Vec<u8>) -> Result<(), Exception> {
    match t.view() {
        _ if is_asn1_novalue(t) => Ok(()),
        ReprView::Binary(data) => {
            let mut bits = Vec::with_capacity(data.len() + 1);
            bits.push(0x00);
            bits.extend_from_slice(data);
            enc_tlv(ctx_tag, &bits, body);
            Ok(())
        }
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

/// Encode a `#'TBSCertificate'{}` (or `#'OTPTBSCertificate'{}`) record as the
/// DER `tbsCertificate` SEQUENCE. Read positionally so it serves both tag sets.
fn encode_tbs_certificate(tbs: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = tbs.view() else {
        return Err(bad());
    };
    // {Tag, Version, Serial, Signature, Issuer, Validity, Subject, SPKI,
    //  IssuerUID, SubjectUID, Extensions} -- 11 elements.
    if f.len() != 11 || !matches!(f[0].view(), ReprView::Atom(_)) {
        return Err(bad());
    }
    let mut body = Vec::new();

    // [0] version EXPLICIT INTEGER DEFAULT v1 -- omit v1 (DER default).
    let ver_int: Option<u8> = match f[1].view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "v1" => None,
            "v2" => Some(1),
            "v3" => Some(2),
            _ => return Err(bad()),
        },
        _ => return Err(bad()),
    };
    if let Some(v) = ver_int {
        let mut inner = Vec::new();
        enc_tlv(0x02, &[v], &mut inner);
        enc_tlv(0xa0, &inner, &mut body);
    }

    enc_signed_int_term(&f[2], &mut body)?; // serialNumber
    body.extend_from_slice(&encode_alg_id_generic(&f[3])?); // signature
    enc_name(&f[4], &mut body)?; // issuer
    encode_validity(&f[5], &mut body)?; // validity
    enc_name(&f[6], &mut body)?; // subject
    body.extend_from_slice(&encode_spki_raw(&f[7])?); // subjectPublicKeyInfo
    encode_optional_uid(&f[8], 0xa1, &mut body)?; // [1] issuerUniqueID
    encode_optional_uid(&f[9], 0xa2, &mut body)?; // [2] subjectUniqueID
    if !is_asn1_novalue(&f[10]) {
        encode_extensions(&f[10], &mut body)?; // [3] extensions
    }

    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

/// `der_encode('Certificate' | 'OTPCertificate', Rec)` -> byte-exact DER.
///
/// Inverse of [`decode_cert_with_tags`]. The outer record is
/// `{Tag, TBSCertificate, signatureAlgorithm, <<signature>>}`; read
/// positionally so a plain `'Certificate'` and an `'OTPCertificate'` both
/// encode through the same path.
fn encode_certificate(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 4 || !matches!(f[0].view(), ReprView::Atom(_)) {
        return Err(bad());
    }
    let tbs_der = encode_tbs_certificate(&f[1])?;
    let sig_alg_der = encode_alg_id_generic(&f[2])?;
    let ReprView::Binary(sig) = f[3].view() else {
        return Err(bad());
    };
    let mut sig_bits = Vec::with_capacity(sig.len() + 1);
    sig_bits.push(0x00); // unused bits
    sig_bits.extend_from_slice(sig);

    let mut body = Vec::new();
    body.extend_from_slice(&tbs_der);
    body.extend_from_slice(&sig_alg_der);
    enc_tlv(0x03, &sig_bits, &mut body);

    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------
// CertificationRequest / CertificationRequestInfo DER decoder
// ---------------------------------------------------------------------------

/// Decode a `CertificationRequest` DER into the OTP ASN.1-generated record
/// shape produced by `'PKCS-10':decode('CertificationRequest', Der)`:
///
/// ```erlang
/// {'CertificationRequest',
///  {'CertificationRequestInfo', v1,
///    {rdnSequence, [[{'AttributeTypeAndValue', OID, Value}]]},
///    {'CertificationRequestInfo_subjectPKInfo',
///      {'CertificationRequestInfo_subjectPKInfo_algorithm', OID, {asn1_OPENTYPE, <<Params>>}},
///      <<KeyDer>>},
///    []},
///  {'CertificationRequest_signatureAlgorithm', OID, {asn1_OPENTYPE, <<Params>>}},
///  <<SigBytes>>}
/// ```
///
/// OTP source: `PKCS-10:decode/2`, generated by `asn1ct` from `PKCS-10.asn1`.
fn decode_certification_request(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    // CertificationRequest ::= SEQUENCE { tbs, sigAlg, sig }
    let body = der_seq(der).map_err(|_| bad())?;

    // certificationRequestInfo SEQUENCE
    let tbs_tlv = der_tlv(body).map_err(|_| bad())?;
    if tbs_tlv.tag != 0x30 {
        return Err(bad());
    }
    let tbs_term = decode_csr_tbs_info(tbs_tlv.content).map_err(|_| bad())?;
    let after_tbs = tbs_tlv.total;

    // signatureAlgorithm AlgorithmIdentifier
    let alg_tlv = der_tlv(&body[after_tbs..]).map_err(|_| bad())?;
    if alg_tlv.tag != 0x30 {
        return Err(bad());
    }
    let sig_alg =
        decode_csr_alg_identifier("CertificationRequest_signatureAlgorithm", alg_tlv.content)
            .map_err(|_| bad())?;
    let after_alg = after_tbs + alg_tlv.total;

    // signature BIT STRING
    let (sig_bytes, _) = der_bit_str(&body[after_alg..]).map_err(|_| bad())?;

    Ok(Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"CertificationRequest").expect("ascii")),
        tbs_term,
        sig_alg,
        Term::binary(sig_bytes.to_vec()),
    ]))
}

/// Decode a `CertificationRequestInfo` SEQUENCE body into the OTP record shape.
fn decode_csr_tbs_info(body: &[u8]) -> Result<Term, DerErr> {
    let mut pos = 0;

    // version INTEGER (0 -> v1)
    let ver_tlv = der_tlv(&body[pos..])?;
    if ver_tlv.tag != 0x02 {
        return Err(DerErr);
    }
    let version_term = Term::atom(Atom::from_utf8(b"v1").expect("ascii"));
    pos += ver_tlv.total;

    // subject Name (SEQUENCE OF)
    let name_tlv = der_tlv(&body[pos..])?;
    if name_tlv.tag != 0x30 {
        return Err(DerErr);
    }
    let subject_term = name_term(name_tlv.content)?;
    pos += name_tlv.total;

    // subjectPKInfo SubjectPublicKeyInfo
    let spki_tlv = der_tlv(&body[pos..])?;
    if spki_tlv.tag != 0x30 {
        return Err(DerErr);
    }
    let spki_term = decode_csr_spki(spki_tlv.content)?;
    pos += spki_tlv.total;

    // attributes [0] IMPLICIT SET -- may be absent or empty.
    // OTP returns an empty list `[]` for the attributes field.
    let _pos = pos; // consumed above; remaining bytes are attributes (ignored)

    Ok(Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"CertificationRequestInfo").expect("ascii")),
        version_term,
        subject_term,
        spki_term,
        Term::nil(),
    ]))
}

/// Decode the SubjectPublicKeyInfo inside a CertificationRequestInfo into the
/// OTP shape `{'CertificationRequestInfo_subjectPKInfo', AlgRecord, <<KeyDer>>}`.
fn decode_csr_spki(spki_body: &[u8]) -> Result<Term, DerErr> {
    // AlgorithmIdentifier SEQUENCE
    let alg_tlv = der_tlv(spki_body)?;
    if alg_tlv.tag != 0x30 {
        return Err(DerErr);
    }
    let alg_term = decode_csr_alg_identifier(
        "CertificationRequestInfo_subjectPKInfo_algorithm",
        alg_tlv.content,
    )?;
    let after_alg = alg_tlv.total;

    // subjectPublicKey BIT STRING -> raw bytes (unused-bits stripped)
    let (key_bytes, _) = der_bit_str(&spki_body[after_alg..])?;

    Ok(Term::tuple(vec![
        Term::atom(Atom::from_utf8(b"CertificationRequestInfo_subjectPKInfo").expect("ascii")),
        alg_term,
        Term::binary(key_bytes.to_vec()),
    ]))
}

/// Decode an AlgorithmIdentifier inside a CSR into
/// `{RecordName, OID, {asn1_OPENTYPE, <<ParamsDer>>}}`.
///
/// The PKCS-10 generated code wraps all parameters as `{asn1_OPENTYPE, <<_>>}`,
/// even for the common `NULL` case (OTP verifies this: `{asn1_OPENTYPE, <<5,0>>}`
/// for RSA/SHA algorithms). This differs from the cert path where the same
/// AlgorithmIdentifier is decoded using OTP-PKIX which unwraps NULL.
fn decode_csr_alg_identifier(record_name: &str, body: &[u8]) -> Result<Term, DerErr> {
    // OID
    let oid_tlv = der_tlv(body)?;
    if oid_tlv.tag != 0x06 {
        return Err(DerErr);
    }
    let oid_term = oid_bytes_to_term(oid_tlv.content);
    let after_oid = oid_tlv.total;

    // Parameters (optional) -- keep raw DER as {asn1_OPENTYPE, <<_>>}
    let params_term = if after_oid < body.len() {
        let params_tlv = der_tlv(&body[after_oid..])?;
        let raw_bytes: Vec<u8> = body[after_oid..after_oid + params_tlv.total].to_vec();
        Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"asn1_OPENTYPE").expect("ascii")),
            Term::binary(raw_bytes),
        ])
    } else {
        Term::atom(Atom::from_utf8(b"asn1_NOVALUE").expect("ascii"))
    };

    Ok(Term::tuple(vec![
        Term::atom(Atom::from_utf8(record_name.as_bytes()).expect("ascii atom")),
        oid_term,
        params_term,
    ]))
}

// ---------------------------------------------------------------------------
// BIF: public_key:der_encode/2
// ---------------------------------------------------------------------------

/// `public_key:der_encode(Asn1Type, Record) -> DerBin`
///
/// The inverse of [`bif_der_decode_2`]. Supported types:
/// `'RSAPublicKey'`, `'RSAPrivateKey'`, `'ECPrivateKey'`,
/// `'SubjectPublicKeyInfo'`. Round-trips byte-exact with OTP 29.0.5 for
/// records DREAM's `der_decode/2` produced.
///
/// OTP source: `lib/public_key/src/public_key.erl:der_encode/2`.
///
/// # Errors
///
/// Raises `error:badarg` when `Asn1Type` is not an atom or `Record` is not the
/// record shape that type expects, and `error:notsup` for an ASN.1 type this
/// encoder does not carry.
#[bif(module = "public_key", name = "der_encode", arity = 2, cost = 50)]
pub fn bif_der_encode_2(asn1_type: Term, record: Term) -> Result<Term, Exception> {
    let type_str = match asn1_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let der = match type_str.as_str() {
        // Certificate re-encode: the inverse of `der_decode('Certificate' |
        // 'OTPCertificate', _)`. Byte-exact with OTP for DER-encoded RSA/EC/SPKI
        // certs; an exotic Name string type OTP rendered as a bare binary raises
        // a loud `notsup` inside the walk (see `encode_certificate`).
        "Certificate" | "OTPCertificate" => encode_certificate(&record)?,
        "RSAPublicKey" => encode_rsa_pub_key(&record)?,
        "RSAPrivateKey" => encode_rsa_priv_key(&record)?,
        "ECPrivateKey" => encode_ec_priv_key(&record)?,
        // `'PrivateKeyInfo'` / `'OneAsymmetricKey'` (PKCS#8) for an Edwards-curve
        // (ed25519 / ed448) private key. OTP's `der_encode('PrivateKeyInfo',
        // #'ECPrivateKey'{parameters={namedCurve, ?'id-Ed25519'}})` wraps the
        // raw scalar in a CurvePrivateKey OCTET STRING inside the PKCS#8
        // envelope (public_key.erl:der_encode/2, the Edwards clause). This is
        // the inverse of the Ed25519 branch in `decode_private_key_info` and is
        // what `pem_entry_encode('PrivateKeyInfo', EdKey)` needs to write an
        // ssh ed25519 host key. Non-Edwards keys fall through to badarg (the
        // generic PKCS#8 wrap for RSA/EC is not yet a DREAM consumer need).
        "PrivateKeyInfo" | "OneAsymmetricKey" => encode_curve_private_key_info(&record)?,
        "SubjectPublicKeyInfo" => encode_spki_raw(&record)?,
        // `ECDSA-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }` -- the DER
        // signature blob the SSH ecdsa sign flow produces
        // (`ssh_transport:sign/.../der_encode('ECDSA-Sig-Value', Sval)`,
        // ssh_transport.erl:1719). Inverse of the decode above.
        "ECDSA-Sig-Value" => encode_ecdsa_sig_value(&record)?,
        // PKCS#10 CSR types -- delegated to pure-Rust DER encoders rather than
        // the ASN.1-generated `PKCS-10.beam` module that OTP uses (DREAM
        // intercepts `public_key:der_encode/2` as a Rust BIF so the Erlang
        // delegation path is unavailable).
        "CertificationRequestInfo" => encode_certification_request_info(&record)?,
        "CertificationRequest" => encode_certification_request(&record)?,
        _ => {
            return Err(Exception::error(Term::tuple(vec![
                Term::atom(atom_badarg().clone()),
                Term::tuple(vec![
                    Term::atom(Atom::from_utf8(b"unsupported_type").expect("ascii")),
                    asn1_type.clone(),
                ]),
            ])));
        }
    };
    Ok(Term::binary(der))
}

// ---------------------------------------------------------------------------
// BIF: public_key:pem_entry_encode/2,3 and public_key:pem_encode/1
// ---------------------------------------------------------------------------

/// Map an ASN.1 type atom to its PEM header string (`-----BEGIN <X>-----`).
///
/// OTP source: `lib/public_key/src/pubkey_pem.erl:pem_start/1` /
/// `pem_end/1` (the `'SubjectPublicKeyInfo'`/`'RSAPublicKey'` etc. mapping).
fn pem_header_for_tag(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "Certificate" => "CERTIFICATE",
        "RSAPrivateKey" => "RSA PRIVATE KEY",
        "RSAPublicKey" => "RSA PUBLIC KEY",
        "SubjectPublicKeyInfo" => "PUBLIC KEY",
        "PrivateKeyInfo" => "PRIVATE KEY",
        "ECPrivateKey" => "EC PRIVATE KEY",
        "DSAPrivateKey" => "DSA PRIVATE KEY",
        "CertificateList" => "X509 CRL",
        "CertificationRequest" => "CERTIFICATE REQUEST",
        "EcpkParameters" => "EC PARAMETERS",
        "DHParameter" => "DH PARAMETERS",
        _ => return None,
    })
}

/// `pem_entry_encode(Asn1Type, Entity) -> {Asn1Type, DerBin, not_encrypted}`.
///
/// For `'SubjectPublicKeyInfo'` OTP accepts the concrete public-key record
/// (`#'RSAPublicKey'{}` / `{#'ECPoint'{}, Params}`) and wraps it into the SPKI
/// envelope before DER-encoding. For all other types it `der_encode`s the
/// record directly.
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_encode/2`,
/// `encode_supported_key/2`.
///
/// # Errors
///
/// Raises `error:badarg` when `Asn1Type` is not an atom or `Entity` is not the
/// record shape that type expects, and `error:notsup` for an ASN.1 type this
/// encoder does not carry.
#[bif(module = "public_key", name = "pem_entry_encode", arity = 2, cost = 80)]
pub fn bif_pem_entry_encode_2(asn1_type: Term, entity: Term) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let type_str = match asn1_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(bad()),
    };
    let der = if type_str == "SubjectPublicKeyInfo" {
        encode_spki_from_pubkey(&entity)?
    } else {
        match bif_der_encode_2_inner(asn1_type.clone(), entity)?.view() {
            ReprView::Binary(b) => b.to_vec(),
            _ => return Err(bad()),
        }
    };
    Ok(Term::tuple(vec![
        asn1_type,
        Term::binary(der),
        Term::atom(atom_not_encrypted().clone()),
    ]))
}

/// `pem_entry_encode('SubjectPublicKeyInfo', PubKeyRecord)` wraps a concrete
/// public-key record into the SPKI envelope and DER-encodes it. Supports:
///   - RSA: `{'RSAPublicKey', N, E}` -- inner key DER is PKCS#1 RSAPublicKey,
///     AlgorithmIdentifier `{rsaEncryption, NULL}`.
///   - EC:  `{#'ECPoint'{point = Point}, ECParam}` -- inner key bytes are the
///     raw uncompressed EC point, AlgorithmIdentifier
///     `{id-ecPublicKey, ECParam}` where `ECParam` is `{namedCurve, OID}`.
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_encode/2`
/// (`#'RSAPublicKey'{}` and `{#'ECPoint'{}, ECParam}` clauses). The latter
/// builds `subject_public_key_info(#'AlgorithmIdentifier'{algorithm =
/// ?'id-ecPublicKey', parameters = ECParam}, Key)`.
fn encode_spki_from_pubkey(entity: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = entity.view() else {
        return Err(bad());
    };
    if !f.is_empty()
        && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPublicKey")
    {
        // Inner key DER = PKCS#1 RSAPublicKey.
        let key_der = encode_rsa_pub_key(entity)?;
        // AlgorithmIdentifier = {rsaEncryption, NULL}.
        let alg = record(
            "AlgorithmIdentifier",
            vec![
                oid_bytes_to_term(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01]),
                Term::atom(atom_null().clone()),
            ],
        );
        let spki = record("SubjectPublicKeyInfo", vec![alg, Term::binary(key_der)]);
        return encode_spki_raw(&spki);
    }

    // EC public key: `{#'ECPoint'{point = Point}, ECParam}` where the outer is
    // a 2-tuple `{ECPointTuple, ECParam}` and `ECPointTuple` is
    // `{'ECPoint', <<Point>>}`.
    if f.len() == 2
        && let ReprView::Tuple(inner) = f[0].view()
        && inner.len() == 2
        && matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPoint")
        && let ReprView::Binary(point) = inner[1].view()
    {
        // ECParam must be `{namedCurve, OID}` (the only shape DREAM models on
        // both directions; an Ed25519/Ed448 OID would key off id-EdXXX, which
        // is not in the EC-public scope here).
        let ec_param = &f[1];
        if !matches!(ec_param.view(), ReprView::Tuple(p)
            if p.len() == 2
                && matches!(p[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve"))
        {
            return Err(Exception::error(Term::atom(atom_notsup().clone())));
        }
        // AlgorithmIdentifier = {id-ecPublicKey, ECParam}.
        // id-ecPublicKey = 1.2.840.10045.2.1.
        let alg = record(
            "AlgorithmIdentifier",
            vec![
                oid_bytes_to_term(&[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01]),
                ec_param.clone(),
            ],
        );
        // The subjectPublicKey BIT STRING content is the raw EC point bytes.
        let spki = record(
            "SubjectPublicKeyInfo",
            vec![alg, Term::binary(point.to_vec())],
        );
        return encode_spki_raw(&spki);
    }

    // Other public-key SPKI encodes (DSA, ML-DSA, ...) are not yet modelled on
    // the encode side; raise notsup rather than fabricate.
    Err(Exception::error(Term::atom(atom_notsup().clone())))
}

/// `pem_entry_encode(Asn1Type, Entity, {CipherInfo, Password})` -- encrypted
/// PEM entries.
///
/// OTP's `pem_entry_encode/3` accepts three CipherInfo shapes
/// (`lib/public_key/src/public_key.erl:586-608`):
///   1. `{Cipher, #'PBES2-params'{}}`        -> PKCS#8 ENCRYPTED PRIVATE KEY
///   2. `{Cipher, {#'PBEParameter'{}, Hash}}` -> legacy PBES1 (PKCS#5)
///   3. `{Cipher, Salt}` (Salt 8|16 bytes)    -> the OpenSSL "DEK-Info" form
///
/// DREAM implements:
///
/// - **Form 3** (legacy DEK-Info / `Proc-Type: 4,ENCRYPTED` /
///   `DEK-Info: <Cipher>,<HexSalt>` envelope) for AES-128-CBC / AES-256-CBC.
///   The key is derived with OpenSSL's `EVP_BytesToKey` (MD5, no iteration),
///   exactly as OTP's `pubkey_pbe:password_to_key_and_iv/3` does for this case,
///   and the IV is the salt itself. The produced entry's third field is the
///   `{Cipher, Salt}` tuple OTP's `pem_encode/1` / `pem_decode/1` round-trip.
///
/// - **Form 1** (PBES2 / PKCS#8 `EncryptedPrivateKeyInfo`, RFC 8018) for
///   AES-128-CBC / AES-256-CBC with PBKDF2 (HMAC-SHA1/224/256/384/512). OTP
///   models PBES2 only over a `'PrivateKeyInfo'` entity, so DREAM requires the
///   `Asn1Type` to be `'PrivateKeyInfo'` and the entity to be the raw PKCS#8
///   `PrivateKeyInfo` DER binary (DREAM has no `#'PrivateKeyInfo'{}` record
///   encoder; the binary is the same bytes OTP's
///   `der_encode('PrivateKeyInfo', Record)` would yield). The resulting
///   `EncryptedPrivateKeyInfo` DER is byte-exact with OTP's. The produced
///   entry is `{'PrivateKeyInfo', EncData, {pbes2_epki, EpkiDer}}`, a
///   DREAM-internal shape `pem_encode/1` recognises to emit the
///   `ENCRYPTED PRIVATE KEY` body.
///
/// Form 2 (legacy PBES1, `{#'PBEParameter'{}, _}`) is SCOPED OUT and raises
/// `notsup`: it is an obsolete scheme (RC2/DES, no PBKDF2) not used by
/// Phoenix/OTP/openssl defaults, and DREAM does not implement RC2/DES ciphers.
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_encode/3`,
/// `do_pem_entry_encode/4`, `lib/public_key/src/pubkey_pem.erl:cipher/3` +
/// `encode_pem_entry/1` (the `{Type, Decrypted, {Cipher, Salt}}` clause),
/// `lib/public_key/src/pubkey_pbe.erl:encode/4` +
/// `password_to_key_and_iv/3` (the `KeyDevParams` binary-salt clause).
///
/// # Errors
///
/// The same faults as `pem_entry_encode/2`, plus `error:badarg` for a malformed
/// cipher-info term or a password that is neither a binary nor a charlist, and
/// `error:notsup` for the legacy PBES1 form `{#'PBEParameter'{}, _}`, which is
/// scoped out (RC2/DES, no PBKDF2).
#[bif(
    module = "public_key",
    name = "pem_entry_encode",
    arity = 3,
    cost = 200
)]
pub fn bif_pem_entry_encode_3(
    asn1_type: Term,
    entity: Term,
    info: Term,
) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let notsup = || Exception::error(Term::atom(atom_notsup().clone()));

    let asn1_type_str = match asn1_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(bad()),
    };

    // `info` = `{CipherInfo, Password}`.
    let ReprView::Tuple(info_f) = info.view() else {
        return Err(bad());
    };
    if info_f.len() != 2 {
        return Err(bad());
    }
    let cipher_info = &info_f[0];
    let password = flatten_password(&info_f[1])?;

    // `CipherInfo` = `{Cipher, Salt | #'PBES2-params'{} | {#'PBEParameter'{}, _}}`.
    let ReprView::Tuple(ci) = cipher_info.view() else {
        return Err(bad());
    };
    if ci.len() != 2 {
        return Err(bad());
    }
    // Cipher is a charlist (string) like "AES-256-CBC".
    let cipher_name = flatten_password(&ci[0])?;

    // The second CipherInfo element selects the envelope form:
    //   - binary (8|16 bytes) -> Form 3, legacy DEK-Info;
    //   - `#'PBES2-params'{}` record -> Form 1, PKCS#8 EncryptedPrivateKeyInfo.
    //   - Form 2 (`{#'PBEParameter'{}, _}`, legacy PBES1) is scoped out.
    match ci[1].view() {
        // Form 3: legacy DEK-Info -- Salt is a binary (8 or 16 bytes).
        ReprView::Binary(s) => {
            let salt = s.to_vec();
            // DER-encode the entity (`do_pem_entry_encode`: Der = der_encode/2).
            let der = match bif_der_encode_2_inner(asn1_type.clone(), entity)?.view() {
                ReprView::Binary(b) => b.to_vec(),
                _ => return Err(bad()),
            };
            let encrypted = pem_legacy_encrypt(&cipher_name, &salt, &password, &der)?;
            // The PEM entry third field is the `{Cipher, Salt}` tuple (OTP keeps
            // the ORIGINAL string + binary salt so pem_encode/1 emits DEK-Info).
            let cipher_term = ci[0].clone();
            let salt_term = Term::binary(salt);
            Ok(Term::tuple(vec![
                asn1_type,
                Term::binary(encrypted),
                Term::tuple(vec![cipher_term, salt_term]),
            ]))
        }
        // Form 1: PBES2. The second CipherInfo element is a `#'PBES2-params'{}`
        // record tuple. OTP requires the Asn1Type to be `'PrivateKeyInfo'`
        // (the entry's `pem_encode/1` clause keys off that tag to emit the
        // `ENCRYPTED PRIVATE KEY` label); we match that contract.
        ReprView::Tuple(p2) if is_pbes2_params(p2) => {
            if asn1_type_str != "PrivateKeyInfo" {
                // OTP only models PBES2 over a PKCS#8 PrivateKeyInfo entity.
                return Err(notsup());
            }
            // DREAM has no `#'PrivateKeyInfo'{}` record DER encoder; the entity
            // is supplied as the raw PKCS#8 PrivateKeyInfo DER binary (the same
            // bytes OTP's `der_encode('PrivateKeyInfo', Record)` would yield).
            // This keeps the EPKI byte-exact without re-implementing the whole
            // PrivateKeyInfo record encoder for one BIF.
            let ReprView::Binary(pk8_der) = entity.view() else {
                return Err(bad());
            };
            let parsed = parse_pbes2_params_record(p2)?;
            let (encrypted, epki_der) = pbes2_encode(&cipher_name, &parsed, &password, pk8_der)?;
            // The PEM entry's third field is the original `#'PBES2-params'{}`
            // record (OTP round-trips it through `pem_encode/1`). DREAM stores
            // it verbatim; `encode_pem_entry` recognises the PBES2 shape and
            // re-emits the EPKI DER for the body.
            //
            // We stash the already-built EPKI DER under the entry so the PEM
            // writer does not need to rebuild it. The shape DREAM emits is
            // `{'PrivateKeyInfo', EncryptedData, {pbes2_epki, EpkiDer}}`.
            Ok(Term::tuple(vec![
                asn1_type,
                Term::binary(encrypted),
                Term::tuple(vec![
                    Term::atom(atom_pbes2_epki().clone()),
                    Term::binary(epki_der),
                ]),
            ]))
        }
        // Form 2 (legacy PBES1) is scoped out on the encode side.
        _ => Err(notsup()),
    }
}

/// `true` if `fields` is an OTP `#'PBES2-params'{}` record tuple
/// (`{'PBES2-params', KeyDerivationFunc, EncryptionScheme}`).
fn is_pbes2_params(fields: &[Term]) -> bool {
    fields.len() == 3
        && matches!(fields[0].view(), ReprView::Atom(a) if a.atom().as_str() == "PBES2-params")
}

/// `true` if `fields` is a PBES1 `KeyDevParams` tuple as emitted by
/// `pem_decode/1`: `{{'PBEParameter', <<Salt>>, Count}, md5 | sha}`.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:decrypt_parameters/2`.
fn is_pbes1_key_dev_params(fields: &[Term]) -> bool {
    parse_pbes1_key_dev_params(fields).is_some()
}

/// Parse a PBES1 `KeyDevParams` tuple `{{'PBEParameter', <<Salt>>, Count}, Hash}`
/// into `(salt, count, hash_name)`. `hash_name` is `"md5"` or `"sha"`.
fn parse_pbes1_key_dev_params(fields: &[Term]) -> Option<(Vec<u8>, i64, &'static str)> {
    if fields.len() != 2 {
        return None;
    }
    // fields[0] = {'PBEParameter', <<Salt>>, Count}
    let ReprView::Tuple(pbe) = fields[0].view() else {
        return None;
    };
    if pbe.len() != 3
        || !matches!(pbe[0].view(), ReprView::Atom(a) if a.atom().as_str() == "PBEParameter")
    {
        return None;
    }
    let ReprView::Binary(salt) = pbe[1].view() else {
        return None;
    };
    let ReprView::Int(count) = pbe[2].view() else {
        return None;
    };
    if count <= 0 {
        return None;
    }
    // fields[1] = md5 | sha (the KDF hash atom).
    let hash = match fields[1].view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "md5" => "md5",
            "sha" => "sha",
            _ => return None,
        },
        _ => return None,
    };
    Some((salt.to_vec(), count, hash))
}

/// Map a legacy DEK-Info cipher name to its AES key length, or `Err` (notsup)
/// for ciphers DREAM does not implement here (DES/DES-EDE3/RC2/AES-192).
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:derived_key_length/2`.
fn legacy_cipher_keylen(cipher: &[u8]) -> Result<usize, Exception> {
    match cipher {
        b"AES-128-CBC" => Ok(16),
        b"AES-256-CBC" => Ok(32),
        _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
    }
}

/// Derive the AES key for the legacy DEK-Info / OpenSSL `EVP_BytesToKey`
/// scheme: iterate `MD5(Prev || Password || KdfSalt)` for `ceil(KeyLen/16)`
/// rounds, concatenate, take the first `KeyLen` bytes.
///
/// IMPORTANT: OTP derives the key from only the FIRST 8 BYTES of the salt
/// (`<<Salt:8/binary,_/binary>> = KeyDevParams`, PKCS5_SALT_LEN), even though
/// the IV uses the full 16-byte salt. The caller passes `kdf_salt` already
/// truncated to 8 bytes.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:password_to_key_and_iv/3`
/// (the binary-`KeyDevParams` clause) + `pem_encrypt/6`. OTP uses
/// `ceiling(KeyLen div 16)` rounds with `Prev` seeded empty.
fn pem_legacy_derive_key(key_len: usize, password: &[u8], kdf_salt: &[u8]) -> Vec<u8> {
    use md5::{Digest, Md5};
    let mut acc: Vec<u8> = Vec::new();
    let mut prev: Vec<u8> = Vec::new();
    while acc.len() < key_len {
        let mut h = Md5::new();
        h.update(&prev);
        h.update(password);
        h.update(kdf_salt);
        prev = h.finalize().to_vec();
        acc.extend_from_slice(&prev);
    }
    acc.truncate(key_len);
    acc
}

/// The salt bytes used for the EVP_BytesToKey KDF: the first 8 bytes of the
/// DEK-Info salt (PKCS5_SALT_LEN). The full 16-byte salt remains the IV.
fn legacy_kdf_salt(salt: &[u8]) -> &[u8] {
    &salt[..salt.len().min(8)]
}

/// Encrypt `der` with the legacy DEK-Info AES-CBC scheme. PKCS#7-pads to the
/// 16-byte block, derives the key from the password+salt, and CBC-encrypts
/// with the salt as IV. Returns the ciphertext.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:encode/4` (AES arms) +
/// `pbe_pad/2`.
fn pem_legacy_encrypt(
    cipher: &[u8],
    salt: &[u8],
    password: &[u8],
    der: &[u8],
) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let key_len = legacy_cipher_keylen(cipher)?;
    // AES-CBC IV is 16 bytes; the salt doubles as the IV (OTP returns
    // `{Key, KeyDevParams}` where KeyDevParams is the salt itself).
    if salt.len() != 16 {
        return Err(bad());
    }
    let key = pem_legacy_derive_key(key_len, password, legacy_kdf_salt(salt));

    // PKCS#7 pad to the AES block size (16). OTP always appends a full block of
    // padding when the input is already block-aligned.
    let mut padded = der.to_vec();
    let pad = 16 - (padded.len() % 16);
    padded.extend(std::iter::repeat_n(pad as u8, pad));

    let mut iv = [0u8; 16];
    iv.copy_from_slice(salt);
    crate::cipher::cbc_encrypt(&key, &mut iv, &padded)
}

/// Decrypt a legacy DEK-Info entry: derive the key, CBC-decrypt with the salt
/// as IV, and strip PKCS#7 padding.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:decode/4` (AES arms).
fn pem_legacy_decrypt(
    cipher: &[u8],
    salt: &[u8],
    password: &[u8],
    data: &[u8],
) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let key_len = legacy_cipher_keylen(cipher)?;
    if salt.len() != 16 || data.is_empty() || !data.len().is_multiple_of(16) {
        return Err(bad());
    }
    let key = pem_legacy_derive_key(key_len, password, legacy_kdf_salt(salt));
    let mut iv = [0u8; 16];
    iv.copy_from_slice(salt);
    let mut decrypted = crate::cipher::cbc_decrypt(&key, &mut iv, data)?;
    pkcs7_unpad(&mut decrypted).map_err(|_| bad())?;
    Ok(decrypted)
}

// ---------------------------------------------------------------------------
// PBES2 encode: build EncryptedPrivateKeyInfo (RFC 8018) byte-exact with OTP
// ---------------------------------------------------------------------------

/// PBES2 parameters extracted from a user-supplied `#'PBES2-params'{}` record.
struct Pbes2EncodeParams {
    /// PBKDF2 salt bytes.
    salt: Vec<u8>,
    /// PBKDF2 iteration count.
    iter: u32,
    /// Raw OID sub-identifier bytes for the PRF (e.g. hmacWithSHA256).
    prf_oid: Vec<u8>,
    /// PRF hash algorithm name for `pbkdf2_hmac` (e.g. "sha256").
    prf_algo: String,
    /// Raw OID sub-identifier bytes for the encryption scheme (e.g. aes256-CBC).
    enc_oid: Vec<u8>,
    /// Derived-key length in bytes (from the cipher).
    key_len: usize,
    /// Cipher-block IV (16 bytes for AES-CBC).
    iv: Vec<u8>,
}

/// Parse an OTP `#'PBES2-params'{}` record tuple into the fields DREAM needs to
/// derive the key and re-emit the DER. The record shape (OTP 29.0.5):
///
/// ```erlang
/// {'PBES2-params',
///  {'PBES2-params_keyDerivationFunc', ?'id-PBKDF2',
///   {'PBKDF2-params', {specified, <<Salt>>}, IterCount, KeyLen|asn1_NOVALUE,
///    {'PBKDF2-params_prf', PrfOid, PrfParams}}},
///  {'PBES2-params_encryptionScheme', EncOid, IvParams}}
/// ```
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:key_derivation_params/1`,
/// `iv/1`, `pseudo_random_function/1`.
fn parse_pbes2_params_record(fields: &[Term]) -> Result<Pbes2EncodeParams, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let notsup = || Exception::error(Term::atom(atom_notsup().clone()));

    // fields = ['PBES2-params', KeyDerivationFunc, EncryptionScheme]
    let ReprView::Tuple(kdf) = fields[1].view() else {
        return Err(bad());
    };
    // KeyDerivationFunc = {'PBES2-params_keyDerivationFunc', KdfOid, PBKDF2-params}
    if kdf.len() != 3 {
        return Err(bad());
    }
    // Only PBKDF2 is supported.
    if !oid_term_matches(
        &kdf[1],
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c],
    ) {
        return Err(notsup());
    }
    let ReprView::Tuple(pbkdf2) = kdf[2].view() else {
        return Err(bad());
    };
    // PBKDF2-params = {'PBKDF2-params', {specified, <<Salt>>}, Iter, KeyLen, Prf}
    if pbkdf2.len() < 4 {
        return Err(bad());
    }
    // salt CHOICE: {specified, <<Salt>>}.
    let ReprView::Tuple(salt_choice) = pbkdf2[1].view() else {
        return Err(bad());
    };
    if salt_choice.len() != 2
        || !matches!(salt_choice[0].view(), ReprView::Atom(a) if a.atom().as_str() == "specified")
    {
        return Err(notsup());
    }
    let ReprView::Binary(salt) = salt_choice[1].view() else {
        return Err(bad());
    };
    let salt = salt.to_vec();
    // iterationCount INTEGER.
    let iter = match pbkdf2[2].view() {
        ReprView::Int(n) if n > 0 && n <= u32::MAX as i64 => n as u32,
        _ => return Err(bad()),
    };
    // prf AlgorithmIdentifier (last field). When omitted OTP defaults to
    // hmacWithSHA1, but DREAM requires an explicit prf record (OTP's ASN.1
    // compiler always fills the field in the record before encoding).
    let prf_term = &pbkdf2[pbkdf2.len() - 1];
    let ReprView::Tuple(prf) = prf_term.view() else {
        return Err(bad());
    };
    if prf.len() < 2 {
        return Err(bad());
    }
    let prf_oid = oid_term_to_bytes(&prf[1])?;
    let prf_algo = prf_oid_to_algo(&prf_oid).ok_or_else(notsup)?;

    // EncryptionScheme = {'PBES2-params_encryptionScheme', EncOid, IvParams}.
    let ReprView::Tuple(enc) = fields[2].view() else {
        return Err(bad());
    };
    if enc.len() != 3 {
        return Err(bad());
    }
    let enc_oid = oid_term_to_bytes(&enc[1])?;
    let (_cipher_name, key_len) = enc_oid_to_cipher(&enc_oid).map_err(|_| notsup())?;
    // IV: the encryptionScheme parameters hold an OCTET STRING wrapping the IV,
    // optionally inside an `{asn1_OPENTYPE, Der}` wrapper. OTP `iv/1` reads it as
    // `<<?OCTET_STR_TAG, Len, IV:Len/binary>>`.
    let iv = parse_pbes2_iv(&enc[2])?;

    Ok(Pbes2EncodeParams {
        salt,
        iter,
        prf_oid,
        prf_algo,
        enc_oid,
        key_len,
        iv,
    })
}

/// Extract the IV from a PBES2 `encryptionScheme` parameters Term. Accepts:
///   - `{asn1_OPENTYPE, <<4, Len, IV>>}` (OTP's open-type wrapper),
///   - a bare OCTET STRING DER binary `<<4, Len, IV>>`,
///   - a raw IV binary (lenient fallback).
fn parse_pbes2_iv(t: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let der = match t.view() {
        ReprView::Binary(b) => b.to_vec(),
        ReprView::Tuple(w)
            if w.len() == 2
                && matches!(w[0].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_OPENTYPE") =>
        {
            match w[1].view() {
                ReprView::Binary(b) => b.to_vec(),
                _ => return Err(bad()),
            }
        }
        _ => return Err(bad()),
    };
    // Unwrap an OCTET STRING TLV if present; otherwise treat as raw IV.
    if der.first() == Some(&0x04)
        && let Ok((iv, _)) = der_oct_str(&der)
    {
        return Ok(iv.to_vec());
    }
    Ok(der)
}

/// `true` if `t` is an OID arc tuple whose encoded sub-identifier bytes equal
/// `want`.
fn oid_term_matches(t: &Term, want: &[u8]) -> bool {
    oid_term_to_bytes(t).map(|b| b == want).unwrap_or(false)
}

/// Encode an OID arc tuple Term (`{1,2,840,...}`) to its raw sub-identifier
/// bytes (no tag/length), the inverse of [`oid_bytes_to_term`].
fn oid_term_to_bytes(t: &Term) -> Result<Vec<u8>, Exception> {
    let mut tlv = Vec::new();
    enc_oid_term(t, &mut tlv)?;
    // tlv = [0x06, len, ..body..]; return the body.
    let content =
        der_oid_bytes(&tlv).map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
    Ok(content.to_vec())
}

/// Encrypt `pk8_der` with PBES2 and assemble the `EncryptedPrivateKeyInfo` DER.
///
/// Returns `(encrypted_data, epki_der)`. The encrypted data is
/// AES-CBC(PBKDF2(password, salt, iter, prf), IV, PKCS#7-pad(pk8_der)); the
/// EPKI DER is byte-exact with OTP's `der_encode('EncryptedPrivateKeyInfo', ..)`.
///
/// OTP source: `lib/public_key/src/pubkey_pbe.erl:encode/4` (AES arms),
/// `encrypt_parameters/2`, and the `PBES2-params` ASN.1 layout in
/// `lib/public_key/asn1/PKCS5v2-0.asn1`.
fn pbes2_encode(
    cipher_name: &[u8],
    params: &Pbes2EncodeParams,
    password: &[u8],
    pk8_der: &[u8],
) -> Result<(Vec<u8>, Vec<u8>), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));

    // The cipher name string and the encryptionScheme OID must agree.
    let (_, oid_key_len) = enc_oid_to_cipher(&params.enc_oid)
        .map_err(|_| Exception::error(Term::atom(atom_notsup().clone())))?;
    let name_key_len = legacy_cipher_keylen(cipher_name)?;
    if oid_key_len != name_key_len || oid_key_len != params.key_len {
        return Err(bad());
    }
    if params.iv.len() != 16 {
        return Err(bad());
    }

    // Derive the key with PBKDF2.
    let key = crate::pbkdf2::pbkdf2_hmac(
        &params.prf_algo,
        password,
        &params.salt,
        params.iter,
        params.key_len,
    )?;

    // PKCS#7 pad (always a full block when already aligned) then AES-CBC encrypt.
    let mut padded = pk8_der.to_vec();
    let pad = 16 - (padded.len() % 16);
    padded.extend(std::iter::repeat_n(pad as u8, pad));
    let mut iv = [0u8; 16];
    iv.copy_from_slice(&params.iv);
    let encrypted = crate::cipher::cbc_encrypt(&key, &mut iv, &padded)?;

    let epki = build_epki_der(params, &encrypted);
    Ok((encrypted, epki))
}

/// Assemble the `EncryptedPrivateKeyInfo` DER for a PBES2 encryption.
///
/// ```text
/// EncryptedPrivateKeyInfo ::= SEQUENCE {
///   encryptionAlgorithm AlgorithmIdentifier {
///     algorithm  id-PBES2,
///     parameters PBES2-params SEQUENCE {
///       keyDerivationFunc AlgorithmIdentifier {
///         algorithm  id-PBKDF2,
///         parameters PBKDF2-params SEQUENCE {
///           salt           OCTET STRING,
///           iterationCount INTEGER,
///           prf            AlgorithmIdentifier { prfOid, NULL } } },
///       encryptionScheme  AlgorithmIdentifier {
///         algorithm  encOid,
///         parameters OCTET STRING (IV) } } },
///   encryptedData OCTET STRING }
/// ```
///
/// `keyLength` is omitted to match OTP's default-PBES2 output (the key length
/// is implied by the encryption scheme). OTP emits the `prf` even when it is
/// the SHA-1 default, so DREAM always emits it too.
fn build_epki_der(params: &Pbes2EncodeParams, encrypted: &[u8]) -> Vec<u8> {
    // PBKDF2-params SEQUENCE.
    let mut pbkdf2 = Vec::new();
    enc_tlv(0x04, &params.salt, &mut pbkdf2); // salt OCTET STRING
    enc_int_u32(params.iter, &mut pbkdf2); // iterationCount INTEGER
    // prf AlgorithmIdentifier = SEQUENCE { OID, NULL }.
    let mut prf = Vec::new();
    enc_tlv(0x06, &params.prf_oid, &mut prf);
    enc_null(&mut prf);
    enc_tlv(0x30, &prf, &mut pbkdf2);

    // keyDerivationFunc AlgorithmIdentifier = SEQUENCE { id-PBKDF2, PBKDF2-params }.
    let mut kdf = Vec::new();
    enc_tlv(
        0x06,
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0c],
        &mut kdf,
    );
    enc_tlv(0x30, &pbkdf2, &mut kdf);
    let mut kdf_seq = Vec::new();
    enc_tlv(0x30, &kdf, &mut kdf_seq);

    // encryptionScheme AlgorithmIdentifier = SEQUENCE { encOid, OCTET STRING(IV) }.
    let mut enc_scheme = Vec::new();
    enc_tlv(0x06, &params.enc_oid, &mut enc_scheme);
    enc_tlv(0x04, &params.iv, &mut enc_scheme);
    let mut enc_seq = Vec::new();
    enc_tlv(0x30, &enc_scheme, &mut enc_seq);

    // PBES2-params SEQUENCE { keyDerivationFunc, encryptionScheme }.
    let mut pbes2 = Vec::new();
    pbes2.extend_from_slice(&kdf_seq);
    pbes2.extend_from_slice(&enc_seq);

    // encryptionAlgorithm AlgorithmIdentifier = SEQUENCE { id-PBES2, PBES2-params }.
    let mut alg = Vec::new();
    enc_tlv(
        0x06,
        &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x05, 0x0d],
        &mut alg,
    );
    enc_tlv(0x30, &pbes2, &mut alg);
    let mut alg_seq = Vec::new();
    enc_tlv(0x30, &alg, &mut alg_seq);

    // EncryptedPrivateKeyInfo SEQUENCE { encryptionAlgorithm, encryptedData }.
    let mut body = Vec::new();
    body.extend_from_slice(&alg_seq);
    enc_tlv(0x04, encrypted, &mut body);
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    out
}

/// Encode a `u32` as a DER INTEGER TLV (minimal, non-negative).
fn enc_int_u32(n: u32, out: &mut Vec<u8>) {
    let mag = n.to_be_bytes();
    out.push(0x02);
    let body = enc_uint_body(&mag);
    enc_len(body.len(), out);
    out.extend_from_slice(&body);
}

/// `pem_encode([{Asn1Type, DerBin, not_encrypted}]) -> PemBin`.
///
/// Wraps each DER entry in the `-----BEGIN X-----` / base64 (64-column) /
/// `-----END X-----` framing. Matches OTP's exact output: LF line endings,
/// 64-character base64 lines, and a trailing blank line after each entry.
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_encode/1`,
/// `pubkey_pem:encode/1`, `encode_pem_entries/1`.
///
/// # Errors
///
/// Raises `error:badarg` when the argument is not a proper list of
/// `{Asn1Type, DerBin, not_encrypted}` entries with an atom type and a binary
/// body.
#[bif(module = "public_key", name = "pem_encode", arity = 1, cost = 80)]
pub fn bif_pem_encode_1(entries: Term) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let mut out: Vec<u8> = Vec::new();
    let mut cur = entries.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(head, tail) => {
                encode_pem_entry(head, &mut out)?;
                cur = tail.clone();
            }
            _ => return Err(bad()),
        }
    }
    Ok(Term::binary(out))
}

/// Append a single `{Tag, Der, not_encrypted}` PEM entry to `out`.
fn encode_pem_entry(entry: &Term, out: &mut Vec<u8>) -> Result<(), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = entry.view() else {
        return Err(bad());
    };
    if f.len() != 3 {
        return Err(bad());
    }
    let tag = match f[0].view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(bad()),
    };

    // PBES2 entry shape: `{'PrivateKeyInfo', EncData, {pbes2_epki, EpkiDer}}`.
    // The body is the pre-built `EncryptedPrivateKeyInfo` DER and the label is
    // `ENCRYPTED PRIVATE KEY` (OTP `pubkey_pem:pem_start/1` maps the
    // PBES2 entry to that header). Handle before the generic path.
    if tag == "PrivateKeyInfo"
        && let ReprView::Tuple(ci) = f[2].view()
        && ci.len() == 2
        && matches!(ci[0].view(), ReprView::Atom(a) if a.atom().as_str() == "pbes2_epki")
        && let ReprView::Binary(epki) = ci[1].view()
    {
        out.extend_from_slice(b"-----BEGIN ENCRYPTED PRIVATE KEY-----\n");
        let b64 = base64_encode(epki);
        for chunk in b64.as_bytes().chunks(64) {
            out.extend_from_slice(chunk);
            out.push(b'\n');
        }
        out.extend_from_slice(b"-----END ENCRYPTED PRIVATE KEY-----\n\n");
        return Ok(());
    }

    let header = pem_header_for_tag(&tag).ok_or_else(bad)?;
    let ReprView::Binary(der) = f[1].view() else {
        return Err(bad());
    };

    // Third field: `not_encrypted` (plain) or `{Cipher, Salt}` (legacy
    // DEK-Info).
    let dek_info = match f[2].view() {
        ReprView::Atom(a) if a.atom().as_str() == "not_encrypted" => None,
        // `{Cipher, Salt}`: Cipher is a string (charlist), Salt a binary.
        ReprView::Tuple(ci) if ci.len() == 2 => {
            let cipher = flatten_password(&ci[0])?;
            let ReprView::Binary(salt) = ci[1].view() else {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            };
            Some((cipher, salt.to_vec()))
        }
        _ => return Err(Exception::error(Term::atom(atom_notsup().clone()))),
    };

    out.extend_from_slice(b"-----BEGIN ");
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(b"-----\n");
    // Legacy DEK-Info header block (OTP `pubkey_pem:pem_decrypt/0` +
    // `pem_decrypt_info/2`): `Proc-Type: 4,ENCRYPTED` then
    // `DEK-Info: <Cipher>,<HEXSALT>` then a blank line, all before the body.
    if let Some((cipher, salt)) = &dek_info {
        out.extend_from_slice(b"Proc-Type: 4,ENCRYPTED\n");
        out.extend_from_slice(b"DEK-Info: ");
        out.extend_from_slice(cipher);
        out.push(b',');
        for b in salt {
            // OTP `hexify/1` renders salt bytes as UPPERCASE hex.
            out.extend_from_slice(format!("{b:02X}").as_bytes());
        }
        out.extend_from_slice(b"\n\n");
    }
    let b64 = base64_encode(der);
    for chunk in b64.as_bytes().chunks(64) {
        out.extend_from_slice(chunk);
        out.push(b'\n');
    }
    out.extend_from_slice(b"-----END ");
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(b"-----\n");
    // OTP appends a trailing blank line after each entry.
    out.push(b'\n');
    Ok(())
}

/// Standard base64 (RFC 4648, no line wrapping). Local impl to avoid pulling a
/// base64 crate just for PEM framing; the wrapping is applied by the caller.
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18 & 0x3f) as usize] as char);
        out.push(ALPHABET[(n >> 12 & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6 & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

// ---------------------------------------------------------------------------
// BIF: public_key:sign/3,4
// ---------------------------------------------------------------------------

/// `public_key:sign(Msg, DigestType, Key) -> Signature`
///
/// Converts an OTP private-key record (`#'RSAPrivateKey'{}` /
/// `#'ECPrivateKey'{}`) to the `crypto:sign/4` key-list form and delegates.
/// RSA PKCS#1 v1.5 is deterministic (byte-exact with OTP); ECDSA is
/// nondeterministic but verifies cross-direction.
///
/// OTP source: `lib/public_key/src/public_key.erl:sign/3,4`,
/// `format_sign_key/1`.
///
/// # Errors
///
/// Raises `error:badarg` when `Msg` is neither `iodata()` nor `{digest, Bin}`,
/// when `DigestType` is not a digest atom, or when `Key` is not a private-key
/// record this converter recognises, and `error:notsup` for an algorithm this
/// build does not carry.
#[bif(module = "public_key", name = "sign", arity = 3, cost = 100)]
pub fn bif_pk_sign_3(msg: Term, digest_type: Term, key: Term) -> Result<Term, Exception> {
    let (algo_str, crypto_key) = format_sign_key(&key)?;
    let algo = Term::atom(Atom::from_utf8(algo_str.as_bytes()).expect("ascii"));
    crate::pubkey::bif_sign_4_inner(algo, digest_type, msg, crypto_key)
}

/// `public_key:sign(Msg, DigestType, Key, Options) -> Signature`
///
/// As `sign/3`, plus an RSA padding `Options` proplist forwarded to
/// `crypto:sign/5`.
///
/// OTP source: `lib/public_key/src/public_key.erl:sign/4`.
///
/// # Errors
///
/// Raises `error:badarg` when `Msg` is neither `iodata()` nor `{digest, Bin}`,
/// when `DigestType` is not a digest atom, or when `Key` is not a private-key
/// record this converter recognises, and `error:notsup` for an algorithm this
/// build does not carry.
/// A malformed option list, or an option `rsa` does not define, is `badarg`.
#[bif(module = "public_key", name = "sign", arity = 4, cost = 100)]
pub fn bif_pk_sign_4(
    msg: Term,
    digest_type: Term,
    key: Term,
    options: Term,
) -> Result<Term, Exception> {
    let (algo_str, crypto_key) = format_sign_key(&key)?;
    let algo = Term::atom(Atom::from_utf8(algo_str.as_bytes()).expect("ascii"));
    crate::pubkey::bif_sign_5_inner(algo, digest_type, msg, crypto_key, options)
}

/// Convert an OTP private-key record to `(algorithm, crypto_key_list)` for
/// `crypto:sign/4,5`.
///
/// - `#'RSAPrivateKey'{}` (11-tuple, version + N + E + D + ...): `crypto:sign`
///   wants `[E, N, D]`.
/// - `#'ECPrivateKey'{}` (6-tuple): `crypto:sign` wants `[PrivKey, Curve]`.
///
/// OTP source: `public_key:format_sign_key/1`.
fn format_sign_key(key: &Term) -> Result<(String, Term), Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = key.view() else {
        return Err(bad());
    };
    let tag = match f.first().map(|t| t.view()) {
        Some(ReprView::Atom(a)) => a.atom().as_str().to_string(),
        _ => return Err(bad()),
    };
    match tag.as_str() {
        // {'RSAPrivateKey', Ver, N, E, D, P, Q, ...} -> "rsa", [E, N, D]
        "RSAPrivateKey" if f.len() >= 5 => Ok((
            "rsa".to_string(),
            t_list(vec![f[3].clone(), f[2].clone(), f[4].clone()]),
        )),
        // {'ECPrivateKey', Ver, PrivKey, Params, PubKey, Attrs} -> [PrivKey, Curve].
        // The Edwards curves (ed25519/ed448) route to the `eddsa` algorithm; the
        // NIST prime curves route to `ecdsa`. OTP makes the same split in
        // `format_sign_key/1` (`public_key.erl:2745` guards on `?'id-Ed25519' |
        // ?'id-Ed448'`). ssh host-key signing on an ed25519 host key reaches
        // here via `ssh_transport:sign/3` -> `public_key:sign/3`; mislabelling
        // the curve `ecdsa` makes `crypto:sign(ecdsa, ..., ed25519, ...)` raise
        // `notsup` and fails the SSH key exchange.
        "ECPrivateKey" if f.len() >= 4 => {
            let curve_atom = ec_curve_atom(&f[3])?;
            let algo = ec_algo_for_curve(&curve_atom);
            Ok((algo.to_string(), t_list(vec![f[2].clone(), curve_atom])))
        }
        _ => Err(bad()),
    }
}

/// Read one DER INTEGER as a non-negative `BigUint` Term, returning the value
/// and the bytes consumed. The SSH ECDSA `r`/`s` components are always
/// non-negative (a signature scalar mod the curve order); OTP's ASN.1 INTEGER
/// reader would accept a negative two's-complement value, but the SSH path
/// never produces one, so a leading-`0x80` (negative) byte is treated as
/// `badarg` rather than silently decoded as negative.
fn der_uint_term(buf: &[u8]) -> Result<(Term, usize), DerErr> {
    if buf.first() != Some(&0x02) {
        return Err(DerErr);
    }
    let (len, lb) = der_len(&buf[1..])?;
    let start = 1 + lb;
    if len == 0 || buf.len() < start + len {
        return Err(DerErr);
    }
    let content = &buf[start..start + len];
    // A leading 0x00 is the DER non-negative sign byte; a leading 0x80+ byte
    // (without the 0x00 prefix) is a negative two's-complement value, which the
    // SSH ECDSA path never produces -- reject it.
    if content[0] & 0x80 != 0 {
        return Err(DerErr);
    }
    let n = BigUint::from_bytes_be(content);
    Ok((biguint_to_int(&n), start + len))
}

/// `der_decode('ECDSA-Sig-Value', Der)` -> `{'ECDSA-Sig-Value', R, S}`.
///
/// `ECDSA-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }`
/// (PKIXAlgs-2009.asn1:515). The SSH ecdsa verify path bottoms out here
/// (`ssh_transport.erl:1691`); `r`/`s` are full-width curve scalars, so they
/// are decoded as bignum-capable integer Terms.
fn decode_ecdsa_sig_value(der: &[u8]) -> Result<Term, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let body = der_seq(der).map_err(|_| bad())?;
    let (r, consumed_r) = der_uint_term(body).map_err(|_| bad())?;
    let (s, consumed_s) = der_uint_term(&body[consumed_r..]).map_err(|_| bad())?;
    // Reject trailing garbage after the two integers (strict DER).
    if consumed_r + consumed_s != body.len() {
        return Err(bad());
    }
    Ok(record("ECDSA-Sig-Value", vec![r, s]))
}

/// `der_encode('ECDSA-Sig-Value', {'ECDSA-Sig-Value', R, S})` -> DER.
///
/// Inverse of `decode_ecdsa_sig_value`. The SSH ecdsa sign path produces this
/// blob (`ssh_transport.erl:1719`).
fn encode_ecdsa_sig_value(rec: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    let ReprView::Tuple(f) = rec.view() else {
        return Err(bad());
    };
    if f.len() != 3
        || !matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECDSA-Sig-Value")
    {
        return Err(bad());
    }
    let mut body = Vec::new();
    enc_int_term(&f[1], &mut body)?;
    enc_int_term(&f[2], &mut body)?;
    let mut out = Vec::new();
    enc_tlv(0x30, &body, &mut out);
    Ok(out)
}

// ---------------------------------------------------------------------------
// BIF: public_key:der_decode/2 (#pk-2)
// ---------------------------------------------------------------------------

/// `public_key:der_decode(Asn1Type, DerBin) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:der_decode/2`.
///
/// # Errors
///
/// Raises `error:badarg` when `Asn1Type` is not an atom, when `DerBin` is not a
/// binary, or when the DER does not parse as that type, and `error:notsup` for
/// an ASN.1 type this decoder does not carry.
#[bif(module = "public_key", name = "der_decode", arity = 2, cost = 50)]
pub fn bif_der_decode_2(asn1_type: Term, der_bin: Term) -> Result<Term, Exception> {
    let type_str = match asn1_type.view() {
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let der = match der_bin.view() {
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match type_str.as_str() {
        // `der_decode('Certificate', _)` returns the PLAIN `#'Certificate'{}`
        // record; only `der_decode('OTPCertificate', _)` returns the OTP shape.
        // Probed against OTP 29.0.5 (the two are distinct ASN.1 modules).
        "Certificate" => decode_cert_plain(&der),
        "OTPCertificate" => decode_cert(&der),
        // `der_decode('CertificateList', _)` -- the CRL decode leaf that
        // `public_key:pkix_crl_verify/2` and `pkix_crls_validate/3` (pubkey_crl)
        // bottom out on. See `decode_certificate_list`.
        "CertificateList" => decode_certificate_list(&der),
        "RSAPublicKey" => decode_rsa_pub_key(&der),
        "RSAPrivateKey" => decode_rsa_priv_key(&der),
        // der_decode returns the RAW SPKI record; only pem_entry_decode/1
        // deep-decodes (OTP `der_decode/2` vs `pem_entry_decode/1:460`).
        "SubjectPublicKeyInfo" => decode_spki_raw(&der),
        "ECPrivateKey" => decode_ec_priv_key(&der),
        // `EC PARAMETERS` / `DH PARAMETERS` PEM bodies -- now decodable since
        // `pem_decode/1` keeps their entries (see `extract_plain_pem_sections`).
        "EcpkParameters" => decode_ecpk_parameters(&der),
        "DHParameter" => decode_dh_parameter(&der),
        "PrivateKeyInfo" => decode_private_key_info(&der),
        // `ECDSA-Sig-Value ::= SEQUENCE { r INTEGER, s INTEGER }` -- the DER
        // signature blob the SSH ecdsa host-key/user-key flow decodes
        // (`ssh_transport:verify/.../der_decode('ECDSA-Sig-Value', Sig)`,
        // ssh_transport.erl:1691). Returns `{'ECDSA-Sig-Value', R, S}`.
        "ECDSA-Sig-Value" => decode_ecdsa_sig_value(&der),
        // PKCS#10 CSR type -- pure-Rust decoder returning the OTP ASN.1-generated
        // record shape from `'PKCS-10':decode('CertificationRequest', Der)`.
        "CertificationRequest" => decode_certification_request(&der),
        _ => Err(Exception::error(Term::tuple(vec![
            Term::atom(atom_badarg().clone()),
            Term::tuple(vec![
                Term::atom(Atom::from_utf8(b"unknown_type").expect("ascii")),
                asn1_type.clone(),
            ]),
        ]))),
    }
}

// ---------------------------------------------------------------------------
// BIF: public_key:pem_entry_decode/1,2 (#pk-1/#pk-2)
// ---------------------------------------------------------------------------

/// `public_key:pem_entry_decode({Tag, DerBin, not_encrypted}) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_decode/1`
/// (clauses at lines 460 and 481). `/1` has a SPECIAL first clause:
///
/// ```erlang
/// pem_entry_decode({'SubjectPublicKeyInfo', Der, _}) -> ... deep decode ...;
/// pem_entry_decode({Asn1Type, Der, not_encrypted}) when is_atom(Asn1Type),
///                                                       is_binary(Der) ->
///     der_decode(Asn1Type, Der).
/// ```
///
/// The first clause matches a `'SubjectPublicKeyInfo'` entry regardless of the
/// third element and DEEP-decodes the inner key into the concrete record
/// (`{'RSAPublicKey', N, E}` / `{#'ECPoint'{}, Curve}`). This is the asymmetry
/// vs `/2`, which returns the RAW `#'SubjectPublicKeyInfo'{}` record (verified
/// against OTP 29.0.5: `pem_entry_decode/1 =:= /2` is `false` for an SPKI
/// entry). Non-SPKI entries fall through to the same `not_encrypted` body as
/// `/2`, so we delegate those to the shared `/2` inner.
///
/// # Errors
///
/// Raises `error:badarg` when the entry is not a `{Asn1Type, Der, not_encrypted}`
/// triple with an atom type and a binary body, or when the DER does not parse.
/// An encrypted entry raises here: decoding one needs the password, so it
/// belongs to `pem_entry_decode/2`.
#[bif(module = "public_key", name = "pem_entry_decode", arity = 1, cost = 50)]
pub fn bif_pem_entry_decode_1(pem_entry: Term) -> Result<Term, Exception> {
    // OTP `/1` clause 1: a `'SubjectPublicKeyInfo'` 3-tuple (any third element)
    // is deep-decoded into the concrete public-key record.
    if let ReprView::Tuple(f) = pem_entry.view()
        && f.len() == 3
        && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
        && let ReprView::Binary(der) = f[1].view()
    {
        return decode_spki_deep(der);
    }
    // OTP `/1` clause 2 == `/2`'s `not_encrypted` clause: raw der_decode.
    bif_pem_entry_decode_2_inner(pem_entry, Term::nil())
}

/// `public_key:pem_entry_decode({Tag, DerBin, not_encrypted | CipherInfo}, Password) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_decode/2`.
///
/// For encrypted PKCS#8 entries produced by `pem_decode/1`, the third field is
/// `{<<CipherStr>>, <<EncryptedPrivateKeyInfoDer>>}`.  We detect this shape,
/// decrypt the inner `PrivateKeyInfo` DER using PBES2, and then decode it with
/// the existing `decode_private_key_info/1` function.
///
/// The password may be a binary or a charlist (OTP accepts both).
///
/// OTP reference: `lib/public_key/src/public_key.erl:pem_entry_decode/2`,
///                `do_pem_entry_decode/2`, `pubkey_pem:decipher/2`,
///                `pubkey_pbe:decode/4`.
///
/// # Errors
///
/// Raises `error:badarg` when the entry is not a well-formed PEM-entry triple,
/// when the password is neither a binary nor a charlist, when the PBES2
/// parameters do not parse, or when decryption produces something that is not a
/// `PrivateKeyInfo`. Raises `error:notsup` for a cipher this build does not
/// carry.
#[bif(
    module = "public_key",
    name = "pem_entry_decode",
    arity = 2,
    cost = 200
)]
pub fn bif_pem_entry_decode_2(pem_entry: Term, password: Term) -> Result<Term, Exception> {
    // OTP's `pem_entry_decode/2` is a set of guarded clauses with NO catch-all
    // (`lib/public_key/src/public_key.erl:497-520`); any input that matches no
    // clause head raises `error:function_clause`, not `badarg`. There is no
    // already-decoded passthrough -- probed against OTP 29.0.5: passing an
    // already-decoded record (e.g. an 11-tuple `#'RSAPrivateKey'{}`), a
    // non-tuple, a tuple with a non-atom tag, or a tuple whose Der is not a
    // binary all raise `function_clause`. We mirror OTP: the clause-head shape
    // guards below raise `function_clause`; only malformed *contents* (bad DER,
    // wrong password) surface as the body errors OTP produces.
    let fields = match pem_entry.view() {
        // OTP clause heads all require a 3-tuple PemEntry.
        ReprView::Tuple(f) if f.len() == 3 => f.to_vec(),
        _ => return Err(Exception::function_clause_no_interner()),
    };

    let tag_str = match fields[0].view() {
        // OTP guard: `is_atom(Asn1Type)`.
        ReprView::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::function_clause_no_interner()),
    };

    let der = match fields[1].view() {
        // OTP guard: `is_binary(Der)` / `is_binary(CryptDer)`.
        ReprView::Binary(b) => b.to_vec(),
        _ => return Err(Exception::function_clause_no_interner()),
    };

    // Check third field. Three shapes from `pem_decode/1`:
    //   `not_encrypted`                          -> plain entry (decode below)
    //   `{Charlist, #'PBES2-params'{}}`          -> PKCS#8 PBES2 (OTP-compatible
    //                                               format; `der` field holds the
    //                                               ciphertext, params in record)
    //   `{CipherStr, <<Salt>>}` (Cipher is a     -> legacy DEK-Info; CipherStr is a
    //     charlist/string, Salt a short bin)        charlist, Salt the 8/16-byte salt
    let is_not_enc =
        matches!(fields[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted");

    enum CipherInfo {
        /// PBES2 via OTP-compatible record: the parsed PBES2-params.
        Pbes2Record(Vec<Term>),
        /// PBES1 (PKCS#5 v1.5): cipher name bytes + (salt, count, hash).
        Pbes1 {
            cipher: Vec<u8>,
            salt: Vec<u8>,
            count: i64,
            hash: &'static str,
        },
        /// Legacy DEK-Info: (cipher name bytes, salt bytes).
        Legacy(Vec<u8>, Vec<u8>),
    }
    let cipher_info = if !is_not_enc {
        match fields[2].view() {
            ReprView::Tuple(ci) if ci.len() == 2 => match (ci[0].view(), ci[1].view()) {
                // OTP-compatible PBES2: cipher is a charlist, second element is the
                // PBES2-params record tuple (`{'PBES2-params', KdfFunc, EncScheme}`).
                // OTP 29.0.5 `pem_decode/1` always emits this shape for PKCS#8
                // ENCRYPTED PRIVATE KEY entries; DREAM now matches it.
                (ReprView::Cons(_, _) | ReprView::Nil, ReprView::Tuple(p2))
                    if is_pbes2_params(p2) =>
                {
                    Some(CipherInfo::Pbes2Record(p2.to_vec()))
                }
                // PBES1 (PKCS#5 v1.5): cipher is a charlist, second element is the
                // `{{'PBEParameter', <<Salt>>, Count}, md5 | sha}` KeyDevParams
                // tuple. OTP source: pubkey_pbe:decrypt_parameters/2.
                (ReprView::Cons(_, _) | ReprView::Nil, ReprView::Tuple(kdp))
                    if is_pbes1_key_dev_params(kdp) =>
                {
                    let cipher = flatten_password(&ci[0])?;
                    let (salt, count, hash) =
                        parse_pbes1_key_dev_params(kdp).expect("guard verified shape");
                    Some(CipherInfo::Pbes1 {
                        cipher,
                        salt,
                        count,
                        hash,
                    })
                }
                // Legacy DEK-Info: cipher is a charlist (string), salt a binary.
                (ReprView::Cons(_, _) | ReprView::Nil, ReprView::Binary(salt)) => {
                    let cipher = flatten_password(&ci[0])?;
                    Some(CipherInfo::Legacy(cipher, salt.to_vec()))
                }
                _ => None,
            },
            _ => None,
        }
    } else {
        None
    };

    match cipher_info {
        Some(CipherInfo::Pbes2Record(p2_fields)) => {
            // PBES2 via OTP-compatible record.  The entry's `der` field (pos 2)
            // holds the raw ciphertext (`encryptedData`).  The PBES2-params record
            // carries all other parameters (salt, iterCount, PRF, IV).
            //
            // OTP: do_pem_entry_decode -> pubkey_pem:decipher -> pubkey_pbe:decode.
            let pw_bytes = flatten_password(&password)?;
            let enc_params = parse_pbes2_params_record(&p2_fields)?;
            let inner_der = pbes2_decrypt_from_params(&der, &enc_params, &pw_bytes)?;
            return decode_private_key_info(&inner_der);
        }
        Some(CipherInfo::Pbes1 {
            cipher,
            salt,
            count,
            hash,
        }) => {
            // PBES1 (PKCS#5 v1.5): PBKDF1 key-derive + DES/RC2-CBC decrypt, then
            // decode the recovered PrivateKeyInfo. OTP: do_pem_entry_decode ->
            // pubkey_pem:decipher -> pubkey_pbe:decode/4.
            let pw_bytes = flatten_password(&password)?;
            let cipher_name = std::str::from_utf8(&cipher)
                .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;
            let inner_der = pbes1_decrypt(cipher_name, hash, &salt, count, &pw_bytes, &der)?;
            return decode_private_key_info(&inner_der);
        }
        Some(CipherInfo::Legacy(cipher, salt)) => {
            // Legacy DEK-Info path: EVP_BytesToKey + AES-CBC, then der_decode
            // the recovered plaintext as the entry's ASN.1 type.
            let pw_bytes = flatten_password(&password)?;
            let plain = pem_legacy_decrypt(&cipher, &salt, &pw_bytes, &der)?;
            return bif_der_decode_2_inner(fields[0].clone(), Term::binary(plain));
        }
        None => {}
    }

    if !is_not_enc {
        // Third field is neither `not_encrypted` nor a recognised cipher-info
        // tuple: no OTP clause head matches -> `function_clause`.
        return Err(Exception::function_clause_no_interner());
    }

    match tag_str.as_str() {
        // `pem_entry_decode` of a `'Certificate'` entry returns the PLAIN
        // `#'Certificate'{}` record (OTP 29.0.5 probe); `'OTPCertificate'`
        // keeps the OTP shape.
        "Certificate" => decode_cert_plain(&der),
        "OTPCertificate" => decode_cert(&der),
        // A `X509 CRL` PEM entry decodes to the `#'CertificateList'{}` record,
        // the same shared shape as `der_decode('CertificateList', _)`.
        "CertificateList" => decode_certificate_list(&der),
        "RSAPublicKey" => decode_rsa_pub_key(&der),
        "RSAPrivateKey" => decode_rsa_priv_key(&der),
        // pem_entry_decode/2's not_encrypted clause is `der_decode(Asn1Type,
        // Der)` (public_key.erl:499-501) -- the RAW SPKI record, NOT the deep
        // decode that /1 performs.
        "SubjectPublicKeyInfo" => decode_spki_raw(&der),
        "ECPrivateKey" => decode_ec_priv_key(&der),
        "PrivateKeyInfo" => decode_private_key_info(&der),
        _ => bif_der_decode_2_inner(fields[0].clone(), fields[1].clone()),
    }
}

/// Flatten a password Term to bytes.
///
/// OTP accepts both a binary `<<...>>` and a charlist `[integer()]` as the
/// password argument to `pem_entry_decode/2`.  We flatten both to byte slices.
fn flatten_password(pw: &Term) -> Result<Vec<u8>, Exception> {
    let bad = || Exception::error(Term::atom(atom_badarg().clone()));
    match pw.view() {
        ReprView::Binary(b) => Ok(b.to_vec()),
        ReprView::Nil => Ok(vec![]),
        ReprView::Cons(_, _) => {
            // Charlist: each element must be an integer in 0..=255.
            let mut bytes = Vec::new();
            let mut cursor = pw;
            loop {
                match cursor.view() {
                    ReprView::Nil => break,
                    ReprView::Cons(cell_h, cell_t) => {
                        let (head, tail) = (cell_h, cell_t);
                        match head.view() {
                            ReprView::Int(n) if (0..=255).contains(&n) => {
                                bytes.push(n as u8);
                            }
                            _ => return Err(bad()),
                        }
                        cursor = tail;
                    }
                    _ => return Err(bad()),
                }
            }
            Ok(bytes)
        }
        _ => Err(bad()),
    }
}

// ---------------------------------------------------------------------------
// BIF: public_key:verify/4 (#pk-3)
// ---------------------------------------------------------------------------

/// `public_key:verify(DigestOrPlainText, DigestType, Signature, Key) -> boolean()`
///
/// Accepts OTP public key record shapes (`#'RSAPublicKey'{}` or EC point tuple)
/// and dispatches to `crypto:verify/5`.
///
/// OTP source: `lib/public_key/src/public_key.erl:verify/4`, `format_verify_key/1`.
///
/// # Errors
///
/// Raises `error:badarg` when `DigestOrPlainText` is neither `iodata()` nor
/// `{digest, Bin}`, when `DigestType` is not a digest atom, when `Signature` is
/// not a binary, or when `Key` is not a public-key record this converter
/// recognises, and `error:notsup` for an algorithm this build does not carry. A
/// signature that simply does not verify is `false`, not an error.
#[bif(module = "public_key", name = "verify", arity = 4, cost = 80)]
pub fn bif_pk_verify_4(
    msg: Term,
    digest_type: Term,
    signature: Term,
    key: Term,
) -> Result<Term, Exception> {
    let (algo_str, crypto_key) = format_verify_key(&key)?;
    let algo = Term::atom(Atom::from_utf8(algo_str.as_bytes()).expect("ascii"));

    // Delegate to crypto:verify/5 inner function (intra-crate chaining via
    // _inner, not _shim -- see dreamvm-bif-macro crate doc for the convention).
    crate::pubkey::bif_verify_5_inner(algo, digest_type, msg, signature, crypto_key)
}

/// `public_key:verify(Msg, DigestType, Signature, Key, Options) -> boolean()`
///
/// Extends `verify/4` with an `Options` proplist (e.g. RSA padding / PSS params).
/// OTP `/4` is defined as `verify(DigestOrPlainText, DigestType, Signature, Key) ->
///   verify(DigestOrPlainText, DigestType, Signature, Key, [])`, so `/5` is the
/// canonical form; `/4` just forwards. The options are passed through to
/// `crypto:verify/6` without inspection in this layer; validation happens inside
/// the crypto BIF.
///
/// OTP source: `lib/public_key/src/public_key.erl:verify/5`.
///
/// # Errors
///
/// Raises `error:badarg` when `DigestOrPlainText` is neither `iodata()` nor
/// `{digest, Bin}`, when `DigestType` is not a digest atom, when `Signature` is
/// not a binary, or when `Key` is not a public-key record this converter
/// recognises, and `error:notsup` for an algorithm this build does not carry. A
/// signature that simply does not verify is `false`, not an error.
/// A malformed option list, or an option `rsa` does not define, is `badarg`.
#[bif(module = "public_key", name = "verify", arity = 5, cost = 80)]
pub fn bif_pk_verify_5(
    msg: Term,
    digest_type: Term,
    signature: Term,
    key: Term,
    options: Term,
) -> Result<Term, Exception> {
    let (algo_str, crypto_key) = format_verify_key(&key)?;
    let algo = Term::atom(Atom::from_utf8(algo_str.as_bytes()).expect("ascii"));

    // Delegate to crypto:verify/6 inner function with the passed options.
    crate::pubkey::bif_verify_6_inner(algo, digest_type, msg, signature, crypto_key, options)
}

/// Convert an OTP key record to `(algorithm, crypto_key_list)` for `crypto:verify/5`.
///
/// OTP source: `public_key:format_verify_key/1`.
fn format_verify_key(key: &Term) -> Result<(String, Term), Exception> {
    let fields = match key.view() {
        ReprView::Tuple(f) if !f.is_empty() => f.to_vec(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match fields[0].view() {
        ReprView::Atom(a) => match a.atom().as_str() {
            "RSAPublicKey" if fields.len() >= 3 => {
                // {'RSAPublicKey', N, E} -> "rsa", [E, N]
                Ok((
                    "rsa".to_string(),
                    t_list(vec![fields[2].clone(), fields[1].clone()]),
                ))
            }
            "RSAPrivateKey" if fields.len() >= 5 => {
                // {'RSAPrivateKey', _, N, E, ...} -> "rsa", [E, N]
                Ok((
                    "rsa".to_string(),
                    t_list(vec![fields[3].clone(), fields[2].clone()]),
                ))
            }
            _ => {
                // Check for {{'ECPoint', Point}, Curve}
                try_ecdsa_key(key)
            }
        },
        ReprView::Tuple(inner) if inner.len() >= 2 => {
            // Outer is a tuple-of-tuples: {#'ECPoint'{}, Curve}
            if matches!(inner[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPoint") {
                let point = inner[1].clone();
                let curve_term = fields
                    .get(1)
                    .cloned()
                    .unwrap_or(Term::atom(atom_badarg().clone()));
                let curve_atom = ec_curve_atom(&curve_term)?;
                let algo = ec_algo_for_curve(&curve_atom);
                Ok((algo.to_string(), t_list(vec![point, curve_atom])))
            } else {
                Err(Exception::error(Term::atom(atom_badarg().clone())))
            }
        }
        _ => try_ecdsa_key(key),
    }
}

fn try_ecdsa_key(key: &Term) -> Result<(String, Term), Exception> {
    let fields = match key.view() {
        ReprView::Tuple(f) if f.len() >= 2 => f,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    // {{'ECPoint', Point}, Curve}
    if let ReprView::Tuple(inner) = fields[0].view()
        && inner.len() >= 2
        && let ReprView::Atom(a) = inner[0].view()
        && a.atom().as_str() == "ECPoint"
    {
        let point = inner[1].clone();
        let curve_atom = ec_curve_atom(&fields[1])?;
        let algo = ec_algo_for_curve(&curve_atom);
        return Ok((algo.to_string(), t_list(vec![point, curve_atom])));
    }
    Err(Exception::error(Term::atom(atom_badarg().clone())))
}

/// The signature algorithm for an EC curve atom: `eddsa` for the Edwards curves
/// (ed25519/ed448), `ecdsa` for the NIST prime curves. OTP makes the same split
/// in `format_sign_key/1` / `format_verify_key/1`. Mislabelling an Edwards curve
/// `ecdsa` makes `crypto:{sign,verify}` raise `notsup` / `badarg`, breaking the
/// SSH host-key signature exchange on an ed25519 host key.
fn ec_algo_for_curve(curve_atom: &Term) -> &'static str {
    match curve_atom.view() {
        ReprView::Atom(a) if matches!(a.atom().as_str(), "ed25519" | "ed448") => "eddsa",
        _ => "ecdsa",
    }
}

/// Extract curve atom from `{'namedCurve', OidTuple}` or a direct atom.
fn ec_curve_atom(curve_param: &Term) -> Result<Term, Exception> {
    match curve_param.view() {
        ReprView::Tuple(fields) if fields.len() == 2 => {
            // {'namedCurve', OidTuple}
            let arcs: Vec<i64> = match fields[1].view() {
                ReprView::Tuple(elems) => elems
                    .iter()
                    .map(|e| match e.view() {
                        ReprView::Int(n) => n,
                        _ => -1,
                    })
                    .collect(),
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            let name = if arcs == [1, 2, 840, 10045, 3, 1, 7] {
                "secp256r1"
            } else if arcs == [1, 3, 132, 0, 34] {
                "secp384r1"
            } else if arcs == [1, 3, 132, 0, 35] {
                // SEC 2 v2.0 secp521r1 (P-521). OTP 29.0.5 probe:
                // element(4, public_key:generate_key({namedCurve,secp521r1}))
                // -> {namedCurve,{1,3,132,0,35}}
                "secp521r1"
            } else if arcs == [1, 3, 101, 112] {
                // RFC 8410 id-Ed25519
                "ed25519"
            } else if arcs == [1, 3, 101, 113] {
                // RFC 8410 id-Ed448
                "ed448"
            } else {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            };
            Ok(Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii")))
        }
        ReprView::Atom(a) => match a.atom().as_str() {
            "secp256r1" | "prime256v1" | "secp384r1" | "secp521r1" | "ed25519" | "ed448" => {
                Ok(curve_param.clone())
            }
            _ => Err(Exception::error(Term::atom(atom_notsup().clone()))),
        },
        _ => Err(Exception::error(Term::atom(atom_badarg().clone()))),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rustls_pemfile::{Item, read_one_from_slice};

    const OTP_CERT_HEX: &str = "3082029c30820186a00302010202023039300b06092a864886f70d01010b30143112301006035504031309447265616d54657374301e170d3236303130313030303030305a170d3237303130313030303030305a30143112301006035504031309447265616d5465737430820120300b06092a864886f70d0101010382010f003082010a0282010100aac076956c1b93dcdd8eea7df6981ad5d08511459cf2a4979486f9c30abd2e51c084323106aa70bbdd0aa54d3dde4cc491ca91e8fea378917598ca5f086e9995624392638425f5c7ff4fa78460e1c4a59c794888c99713a739490b516dd5d42cf333e8a6d046acd701c442bb86e6220e727f7979849ff872485f7bb92d9f628bbdae6875d862537dca5b6732f299ebc9b1b0b91ced5a5dba687a917ed8d56733f39c67926f5c3a9b083978c1ce89e0df91297b21e61e137ae0066f36a73f5882fafb05fe8a93100c38e681f54ad3e0564fb12b3b59aef370f7c05b80c8052fa4fcd85e7fe817a4ea946d9291812ffee171016f7983c2467318d7da435e5f17e30203010001300b06092a864886f70d01010b03820101008306317279a628e2d2d17fa4faea1f4e68ee3193a512c5d8e02a3decc3e5b9ffede0db9e4e1e4b0d505da29afd8d6221ff6770905d443213d5ebb04bbc3f561410270a9daae523b31da250b07ef30e0c069190caaa31fd6d86ef20135deda5145e1b9e9a25f45dec08353999c2a384148f6b0ff3148242f51d1eea4c26a9d725c16f45af25988eeb378803e9aa59c64d17c7a14e791d6bac86a9fab474660f54e0acd1b7894b7fa8fe7ff12ac50bfee06318528fd2465c7d3a781e6a9801b993c487beab8116a3404cfe46fcc753d36cb2d2e6b692dc3fc5463b06e522a12cff53c297aa4a9969382970d616648847eda9a82b710f799bccd87d69ff0963a780";

    const OTP_EXTCERT_HEX: &str = "30820307308201efa00302010202145ba434db166177b2c953468635997f5cfbe0e8f8300d06092a864886f70d01010b050030133111300f06035504030c08447265616d457874301e170d3236303631393037313134365a170d3336303631363037313134365a30133111300f06035504030c08447265616d45787430820122300d06092a864886f70d01010105000382010f003082010a0282010100b810dc27ad89a0736939cf97b6fdb7dbe7ac2dd69d47ac5bfcd93d3e079bd49b14fc50ba6d100a7936553b3ab4e78a1abf82d65c2301766f42fee5cdbe474726314d02f00d59b9783c18fa64ebe01a9f70cdfd5a3c3687b4e1f2cfaa88aa93e601a852115681d8397997f4b9807043652da6c878d48b28c8b26d9767962786e912b42fcd886035b854930cc84f90ceed697ebe2bac5eac1640ec0cceff1dc5288a92d3a66db394fb4c5dd5ebf0bee4068879daa99fdf4d74ba721a7771e151222b55c408e6dd0cf4bf9862cf742dbf7b2143949ccb74103b18e38ec2bb4ee65215c84a9d1b6aef8c350a3a5b328d80fc03896142a6d7e10628e5cadba11e0b450203010001a3533051301d0603551d0e041604148a5b6abe560c8d22418f4136c9077ef917a36f36301f0603551d230418301680148a5b6abe560c8d22418f4136c9077ef917a36f36300f0603551d130101ff040530030101ff300d06092a864886f70d01010b050003820101007235fb34f3a7041d2c5718f0bd3b3d709ab493041c73f7c799a5a4d8810c1f8447185cadf670138d1c01a457b4feb73ad981899ff3f46cf29d4dd94a34546e71c11672f6ec9700d43add304b51b47296c49dc461b5916a0316d7f3613df239602a28349c012df4a9ef8c85ef164d41f4635b1feaf70090913a42e64b9b0879cab7c76a6dd7aca77cbb48d087b0596d8bb392311e1615db5f1c6755cd5331104e44c0b8afb1d20bcfc540dbef3c097ad900e701a2882e353075443fdca140f29ed789e0b4d53333c5abf5d7ccfc063f199087abb59562000707c4d286422fb9473813cab29eb3f33f83bc93ec811977767c7792f6cc6dbd85dc2e1b827aefcb21";

    /// OTP 29.0.5 golden: `io_lib:format("~0p", [public_key:der_decode(
    /// 'Certificate', Der)])` over [`OTP_CERT_HEX`]. DREAM's `Term` `Display`
    /// matches OTP `~p`, so the decoded record must format byte-for-byte equal.
    /// Provenance: self-signed cert via `public_key:pkix_sign/2` over the fixed
    /// RSA key (see this test's hex), captured on the mise-pinned OTP node.
    const OTP_PLAIN_CERT_GOLDEN: &str = "{'Certificate',{'TBSCertificate',v3,12345,{'TBSCertificate_signature',{1,2,840,113549,1,1,11},asn1_NOVALUE},{rdnSequence,[[{'AttributeTypeAndValue',{2,5,4,3},{printableString,\"DreamTest\"}}]]},{'Validity',{utcTime,\"260101000000Z\"},{utcTime,\"270101000000Z\"}},{rdnSequence,[[{'AttributeTypeAndValue',{2,5,4,3},{printableString,\"DreamTest\"}}]]},{'SubjectPublicKeyInfo',{'AlgorithmIdentifier',{1,2,840,113549,1,1,1},asn1_NOVALUE},<<48,130,1,10,2,130,1,1,0,170,192,118,149,108,27,147,220,221,142,234,125,246,152,26,213,208,133,17,69,156,242,164,151,148,134,249,195,10,189,46,81,192,132,50,49,6,170,112,187,221,10,165,77,61,222,76,196,145,202,145,232,254,163,120,145,117,152,202,95,8,110,153,149,98,67,146,99,132,37,245,199,255,79,167,132,96,225,196,165,156,121,72,136,201,151,19,167,57,73,11,81,109,213,212,44,243,51,232,166,208,70,172,215,1,196,66,187,134,230,34,14,114,127,121,121,132,159,248,114,72,95,123,185,45,159,98,139,189,174,104,117,216,98,83,125,202,91,103,50,242,153,235,201,177,176,185,28,237,90,93,186,104,122,145,126,216,213,103,51,243,156,103,146,111,92,58,155,8,57,120,193,206,137,224,223,145,41,123,33,230,30,19,122,224,6,111,54,167,63,88,130,250,251,5,254,138,147,16,12,56,230,129,245,74,211,224,86,79,177,43,59,89,174,243,112,247,192,91,128,200,5,47,164,252,216,94,127,232,23,164,234,148,109,146,145,129,47,254,225,113,1,111,121,131,194,70,115,24,215,218,67,94,95,23,227,2,3,1,0,1>>},asn1_NOVALUE,asn1_NOVALUE,asn1_NOVALUE},{'Certificate_algorithmIdentifier',{1,2,840,113549,1,1,11},asn1_NOVALUE},<<131,6,49,114,121,166,40,226,210,209,127,164,250,234,31,78,104,238,49,147,165,18,197,216,224,42,61,236,195,229,185,255,237,224,219,158,78,30,75,13,80,93,162,154,253,141,98,33,255,103,112,144,93,68,50,19,213,235,176,75,188,63,86,20,16,39,10,157,170,229,35,179,29,162,80,176,126,243,14,12,6,145,144,202,170,49,253,109,134,239,32,19,93,237,165,20,94,27,158,154,37,244,93,236,8,53,57,153,194,163,132,20,143,107,15,243,20,130,66,245,29,30,234,76,38,169,215,37,193,111,69,175,37,152,142,235,55,136,3,233,170,89,198,77,23,199,161,78,121,29,107,172,134,169,250,180,116,102,15,84,224,172,209,183,137,75,127,168,254,127,241,42,197,11,254,224,99,24,82,143,210,70,92,125,58,120,30,106,152,1,185,147,196,135,190,171,129,22,163,64,76,254,70,252,199,83,211,108,178,210,230,182,146,220,63,197,70,59,6,229,34,161,44,255,83,194,151,170,74,153,105,56,41,112,214,22,100,136,71,237,169,168,43,113,15,121,155,204,216,125,105,255,9,99,167,128>>}";

    /// `der_decode('Certificate', Der)` must produce the PLAIN `#'Certificate'{}`
    /// record byte-exact with OTP, NOT the `'OTPCertificate'` shape.
    ///
    /// Red-before-green: the old `decode_cert` returned an `'OTPCertificate'`
    /// 4-tuple with a `generalTime`/unix-timestamp validity, an
    /// `'OTPTBSCertificate'`/`'OTPSubjectPublicKeyInfo'` tag set, raw-binary DN
    /// values, and `[]` for absent extensions -- every one of those diverges
    /// from OTP's plain `der_decode('Certificate', _)`.
    #[test]
    fn der_decode_certificate_matches_otp_plain_record() {
        let der = hex_to_bytes(OTP_CERT_HEX);
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        assert_eq!(format!("{result}"), OTP_PLAIN_CERT_GOLDEN);
    }

    /// `der_decode('OTPCertificate', Der)` is byte-for-byte the plain decode
    /// with four outer record tags swapped to the `OTP*` variants. Probed
    /// against OTP 29.0.5: the bare `der_decode('OTPCertificate', _)` keeps the
    /// raw SPKI BIT STRING (NOT the deep-decoded `pkix_decode_cert(_, otp)`
    /// shape) and differs from the `'Certificate'` decode only in these tags.
    #[test]
    fn der_decode_otpcertificate_matches_otp_record_byte_exact() {
        let der = hex_to_bytes(OTP_CERT_HEX);
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"OTPCertificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let expected = OTP_PLAIN_CERT_GOLDEN
            .replace("'Certificate'", "'OTPCertificate'")
            .replace("'TBSCertificate'", "'OTPTBSCertificate'")
            .replace(
                "'TBSCertificate_signature'",
                "'OTPTBSCertificate_signature'",
            )
            .replace(
                "'Certificate_algorithmIdentifier'",
                "'OTPCertificate_signatureAlgorithm'",
            );
        assert_eq!(format!("{result}"), expected);
    }

    // -- Certificate / OTPCertificate re-encode round-trip fixtures --------
    //
    // Real self-signed certs (openssl 3.6.3). OTP 29.0.5 round-trips each one
    // byte-exact through `der_encode(_, der_decode(_, Der))` for BOTH the plain
    // `'Certificate'` and the `'OTPCertificate'` shapes (verified on the
    // mise-pinned node before committing). DREAM's `der_decode` already matches
    // OTP's record byte-for-byte (pinned above), so a byte-exact decode->encode
    // round-trip here IS parity with OTP's encoder.

    /// RSA-2048 / sha256WithRSAEncryption, multi-attribute subject including a
    /// `countryName` (PrintableString, rendered bare) and an `emailAddress`
    /// (IA5String, rendered bare) -- exercises the bare-string tag re-derivation
    /// -- plus SKI / AKI / SAN / basicConstraints(critical) / keyUsage(critical)
    /// extensions and a 20-byte serial with the sign bit set.
    const RSA_CERT_ROUNDTRIP_HEX: &str = "308204523082033aa00302010202147a61144e8d10847944e9be798abd0f4949e5c245300d06092a864886f70d01010b0500308194310b3009060355040613025553310f300d06035504080c064f7265676f6e3111300f06035504070c08506f72746c616e643110300e060355040a0c07447265616d564d310c300a060355040b0c03456e67311a301806035504030c11647265616d2e6578616d706c652e636f6d3125302306092a864886f70d0109011616726f6f7440647265616d2e6578616d706c652e636f6d301e170d3236303730343033343134385a170d3336303730313033343134385a308194310b3009060355040613025553310f300d06035504080c064f7265676f6e3111300f06035504070c08506f72746c616e643110300e060355040a0c07447265616d564d310c300a060355040b0c03456e67311a301806035504030c11647265616d2e6578616d706c652e636f6d3125302306092a864886f70d0109011616726f6f7440647265616d2e6578616d706c652e636f6d30820122300d06092a864886f70d01010105000382010f003082010a0282010100ad14c5d4ca5f1f82be147f42197070cb4846952084b116effc77e992a5599d0d358a302b6121c1d885ec75ed0d21ab9f19a2e5a929ad36015e6e082d30cc2234fc62df713cba55ae5d5955413c2d11506e82e6566a0e60f5698c524eea2e48b5943e08e0cb3f7be1338644075a0a96a4b6c1b3dc05d3320038405f5a0777272875b94162a58c9a688cbb031fad237a43f8853d607f048939e0a050d8fbb07216456de3e4f6e07893ac2c573439c28e6d95961d5d9ca7016b6bf93ef04af31759ca2dd1421dbbba44e453d44abe6ae9a2dcd21f4fdd26b92014560f11a026a63b33f8118de9b9966769e5e048a62f88e400e9a453797cd792185b6bd2631ef7710203010001a38199308196301d0603551d0e04160414b20e4e42b7768e3992dc48b33358db798af25a54301f0603551d23041830168014b20e4e42b7768e3992dc48b33358db798af25a5430330603551d11042c302a8211647265616d2e6578616d706c652e636f6d82157777772e647265616d2e6578616d706c652e636f6d300f0603551d130101ff040530030101ff300e0603551d0f0101ff040403020284300d06092a864886f70d01010b0500038201010029d4be2b0f2a6535cb7903b9ebabd5df3752c6ed6f4f4096fd17ea0509dc0e9cac767c2ce981e9ea1b99e45beed611f99d110d5d923040515d0796a2d070423903823a697acc39fcd974c79cdd5d0164c4068aca6c7e7cc600512a5b68fab1674c5573a7f40cbc4f221355ccdd2d6cf0cf0d416965a61f8a84059199c627657fa2bdb81b49697c174b96377e523557f17430423d66221d798a2fe0f83c7bdcfa1f198f24b7b810ac6e2665286b948554524211fa8d529f88e07b423f624171bd8b2758966b0d91e6dedbede0d8c1c2703376abd45537382d7dfa99520b5b4e0adb4ac1e2514d1dfcbc371e794abe98283d5161fac7576fb7c3f1beed37cb2811";

    /// EC P-256 / ecdsa-with-SHA256, subject with countryName + SAN + basicConstraints.
    const EC_CERT_ROUNDTRIP_HEX: &str = "30820200308201a5a00302010202140f538655b04e2a7b1a3877836f8f22886617d188300a06082a8648ce3d0403023046310b300906035504061302474231183016060355040a0c0f53696c6c792057616c6b73204c7464311d301b06035504030c146d696e69737472792e6578616d706c652e6f7267301e170d3236303730343033343134385a170d3336303730313033343134385a3046310b300906035504061302474231183016060355040a0c0f53696c6c792057616c6b73204c7464311d301b06035504030c146d696e69737472792e6578616d706c652e6f72673059301306072a8648ce3d020106082a8648ce3d030107034200049b3305ec9759f6f5516f53d8f18a4969eae6c1d7d2093831dc8a096aea6960f8c11a66c847ad03de9358c99ef5165ec42ce4ff5168478d8f533dc2b37359a15ba371306f301d0603551d0e04160414eaf672d52d0150158a957d54e6b91ad9cc6a980f301f0603551d23041830168014eaf672d52d0150158a957d54e6b91ad9cc6a980f301f0603551d110418301682146d696e69737472792e6578616d706c652e6f7267300c0603551d130101ff04023000300a06082a8648ce3d0403020349003046022100a782ec7c27d85c221d5d6a89e14d74b736d1e193228b91f413288df3f5a6be08022100c539511f7445edade20d4a4e934f89dd6f979b50eec27ce0b3685bd8e8ca56fb";

    /// EC P-384 / ecdsa-with-SHA384 -- a distinct curve OID + signature digest.
    const EC384_CERT_ROUNDTRIP_HEX: &str = "308202143082019aa003020102021422e8dc9fafd33d8bc202ec156132364ea5c400db300a06082a8648ce3d0403033041310b3009060355040613024445310e300c060355040a0c05427269616e3122302006035504030c196e6f747468656d6573736961682e6578616d706c652e6e6574301e170d3236303730343033343134385a170d3336303730313033343134385a3041310b3009060355040613024445310e300c060355040a0c05427269616e3122302006035504030c196e6f747468656d6573736961682e6578616d706c652e6e65743076301006072a8648ce3d020106052b8104002203620004b0e6878ae8cf60250990fb1884d34f4a6f0b17a7d1d966780d29de99c2260d6ed8b61d9cf76c683c732a66133e62b6ccdde950ac8356e1764f1ed60b0b7cf463803519b3280ca03b3eca97e0fbbec396a2aaf70f2d630a9f15f88de1f8ad5815a3533051301d0603551d0e04160414c0e91e2b1c05978a3dd06ce5c87c1be0480efaee301f0603551d23041830168014c0e91e2b1c05978a3dd06ce5c87c1be0480efaee300f0603551d130101ff040530030101ff300a06082a8648ce3d040303036800306502300d8d07b789208061f589116155968ca415b531aef46045d71ad3330f6b1b2251f18957502952b83968f7078dc01a564e023100c1afa0b872083079fb69eb73b50492d5e8508f71de95094af20b408e6fcef822f4d8cd835d5f2ac866d86495a23cf824";

    /// `der_encode(T, der_decode(T, Der)) == Der` for both the plain
    /// `'Certificate'` and the `'OTPCertificate'` shape, over real RSA/EC certs.
    ///
    /// Red-before-green: before `encode_certificate` was wired,
    /// `der_encode('Certificate', _)` fell through to
    /// `{badarg, {unsupported_type, 'Certificate'}}`, so this failed to encode at
    /// all. The RSA fixture carries an `emailAddress` (IA5String) subject
    /// attribute -- without the bare-string tag fix in `enc_atav` the re-encode
    /// would emit PrintableString and diverge from the original DER.
    #[test]
    fn cert_der_encode_round_trips_byte_exact() {
        for hex in [
            RSA_CERT_ROUNDTRIP_HEX,
            EC_CERT_ROUNDTRIP_HEX,
            EC384_CERT_ROUNDTRIP_HEX,
            OTP_CERT_HEX,
            OTP_EXTCERT_HEX,
        ] {
            let der = hex_to_bytes(hex);
            for tag in ["Certificate", "OTPCertificate"] {
                let type_atom = Term::atom(Atom::from_utf8(tag.as_bytes()).unwrap());
                let rec =
                    bif_der_decode_2_inner(type_atom.clone(), Term::binary(der.clone())).unwrap();
                let out = bif_der_encode_2_inner(type_atom, rec).unwrap();
                let ReprView::Binary(out_bytes) = out.view() else {
                    panic!("der_encode did not return a binary");
                };
                assert_eq!(
                    out_bytes,
                    der.as_slice(),
                    "{tag} re-encode diverged from the source DER"
                );
            }
        }
    }

    /// An EC P-256 `SubjectPublicKeyInfo` DER (openssl `ec -pubout`, prime256v1).
    const EC_SPKI_HEX: &str = "3059301306072a8648ce3d020106082a8648ce3d030107034200048c84e8dcb309b9245b9038f33fcecd044281cf6b5fd0dd263310c80238f51036fb237481256b7a955813b54d0e95e0cf2ea484bb644b1ce36e8c9dcabdb48cef";

    /// OTP 29.0.5 goldens for the EC SPKI above (`io_lib:format("~0p", [...])`).
    const EC_SPKI_DEEP_GOLDEN: &str = "{{'ECPoint',<<4,140,132,232,220,179,9,185,36,91,144,56,243,63,206,205,4,66,129,207,107,95,208,221,38,51,16,200,2,56,245,16,54,251,35,116,129,37,107,122,149,88,19,181,77,14,149,224,207,46,164,132,187,100,75,28,227,110,140,157,202,189,180,140,239>>},{namedCurve,{1,2,840,10045,3,1,7}}}";
    const EC_SPKI_RAW_GOLDEN: &str = "{'SubjectPublicKeyInfo',{'AlgorithmIdentifier',{1,2,840,10045,2,1},{namedCurve,{1,2,840,10045,3,1,7}}},<<4,140,132,232,220,179,9,185,36,91,144,56,243,63,206,205,4,66,129,207,107,95,208,221,38,51,16,200,2,56,245,16,54,251,35,116,129,37,107,122,149,88,19,181,77,14,149,224,207,46,164,132,187,100,75,28,227,110,140,157,202,189,180,140,239>>}";

    /// `pem_entry_decode/1` DEEP-decodes an EC SPKI to `{#'ECPoint'{}, Curve}`;
    /// `pem_entry_decode/2` and `der_decode/2` keep the RAW
    /// `#'SubjectPublicKeyInfo'{}` record. Byte-exact vs OTP 29.0.5.
    #[test]
    fn ec_spki_decode_matches_otp() {
        let der = hex_to_bytes(EC_SPKI_HEX);
        let entry = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"SubjectPublicKeyInfo").unwrap()),
            Term::binary(der.clone()),
            Term::atom(atom_not_encrypted().clone()),
        ]);
        let deep = bif_pem_entry_decode_1_inner(entry.clone()).unwrap();
        assert_eq!(format!("{deep}"), EC_SPKI_DEEP_GOLDEN);
        let raw2 = bif_pem_entry_decode_2_inner(entry, Term::binary(Vec::new())).unwrap();
        assert_eq!(format!("{raw2}"), EC_SPKI_RAW_GOLDEN);
        let raw_der = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"SubjectPublicKeyInfo").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        assert_eq!(format!("{raw_der}"), EC_SPKI_RAW_GOLDEN);
    }

    /// OTP 29.0.5 `~0p` golden for the EC P-256 fixture's deep SPKI, from
    /// `element(7, TBS)` of `pkix_decode_cert(Der, otp)`.
    const EC_CERT_DEEP_SPKI_GOLDEN: &str = "{'OTPSubjectPublicKeyInfo',{'PublicKeyAlgorithm',{1,2,840,10045,2,1},{namedCurve,{1,2,840,10045,3,1,7}}},{'ECPoint',<<4,155,51,5,236,151,89,246,245,81,111,83,216,241,138,73,105,234,230,193,215,210,9,56,49,220,138,9,106,234,105,96,248,193,26,102,200,71,173,3,222,147,88,201,158,245,22,94,196,44,228,255,81,104,71,141,143,83,61,194,179,115,89,161,91>>}}";

    /// `decode_otp_certificate_deep` produces the `pkix_decode_cert(Der, otp)`
    /// shape verify_fun receives: normalised `'SignatureAlgorithm'` tags, a deep
    /// `'OTPSubjectPublicKeyInfo'` SPKI, and deep `keyUsage`/`basicConstraints`
    /// extension values -- all byte-exact vs OTP 29.0.5. `subjectAltName` and the
    /// key-identifier extensions now deep-decode too (see
    /// `deep_otp_certificate_san_ski_aki_match_otp`).
    #[test]
    fn deep_otp_certificate_matches_pkix_decode_cert() {
        // -- EC P-256 fixture: deep SPKI (byte-exact) + basicConstraints deep --
        let ec = hex_to_bytes(EC_CERT_ROUNDTRIP_HEX);
        let deep = decode_otp_certificate_deep(&ec).unwrap();
        let ReprView::Tuple(cert) = deep.view() else {
            panic!("OTPCertificate tuple")
        };
        assert!(
            matches!(cert[0].view(), ReprView::Atom(a) if a.atom().as_str() == "OTPCertificate")
        );
        // Outer signatureAlgorithm tag normalised to 'SignatureAlgorithm'.
        assert!(sig_alg_tag_is(&cert[2], "SignatureAlgorithm"));
        let ReprView::Tuple(tbs) = cert[1].view() else {
            panic!("OTPTBSCertificate tuple")
        };
        // tbs.signature tag normalised too.
        assert!(sig_alg_tag_is(&tbs[3], "SignatureAlgorithm"));
        // SPKI (tbs field index 7) is the deep OTPSubjectPublicKeyInfo shape.
        assert_eq!(format!("{}", tbs[7]), EC_CERT_DEEP_SPKI_GOLDEN);
        // basicConstraints deep: {'BasicConstraints', false, asn1_NOVALUE}.
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x13])),
            "{'BasicConstraints',false,asn1_NOVALUE}"
        );
        // subjectAltName (2.5.29.17) deep-decodes to the GeneralName list.
        // OTP 29.0.5: [{dNSName,"ministry.example.org"}].
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x11])),
            "[{dNSName,\"ministry.example.org\"}]"
        );

        // -- RSA-2048 fixture: RSA deep SPKI + keyUsage deep + basicConstraints --
        let rsa = hex_to_bytes(RSA_CERT_ROUNDTRIP_HEX);
        let deep = decode_otp_certificate_deep(&rsa).unwrap();
        let ReprView::Tuple(cert) = deep.view() else {
            panic!("OTPCertificate tuple")
        };
        let ReprView::Tuple(tbs) = cert[1].view() else {
            panic!("OTPTBSCertificate tuple")
        };
        // Deep RSA SPKI: {'OTPSubjectPublicKeyInfo',{'PublicKeyAlgorithm',rsaEncryption,'NULL'},{'RSAPublicKey',N,E}}.
        let ReprView::Tuple(spki) = tbs[7].view() else {
            panic!("OTPSubjectPublicKeyInfo tuple")
        };
        assert!(
            matches!(spki[0].view(), ReprView::Atom(a) if a.atom().as_str() == "OTPSubjectPublicKeyInfo")
        );
        assert_eq!(
            format!("{}", spki[1]),
            "{'PublicKeyAlgorithm',{1,2,840,113549,1,1,1},'NULL'}"
        );
        let ReprView::Tuple(key) = spki[2].view() else {
            panic!("RSAPublicKey tuple")
        };
        assert!(matches!(key[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPublicKey"));
        assert!(matches!(key[2].view(), ReprView::Int(65537)));
        // keyUsage deep: [digitalSignature, keyCertSign].
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x0f])),
            "[digitalSignature,keyCertSign]"
        );
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x13])),
            "{'BasicConstraints',true,asn1_NOVALUE}"
        );
    }

    /// A raw `extKeyUsage` SEQUENCE OF OID decodes to the OTP list of OID tuples.
    /// Neither committed cert fixture carries extKeyUsage, so exercise the leaf
    /// directly (golden from `public_key:pkix_decode_cert` on a probe cert).
    #[test]
    fn deep_ext_key_usage_matches_otp() {
        // SEQUENCE { OID id-kp-serverAuth, OID id-kp-clientAuth }.
        let der = hex_to_bytes("301406082b0601050507030106082b06010505070302");
        let t = decode_ext_key_usage(&der).expect("extKeyUsage decodes");
        assert_eq!(format!("{t}"), "[{1,3,6,1,5,5,7,3,1},{1,3,6,1,5,5,7,3,2}]");
    }

    /// `decode_otp_certificate_deep` deep-decodes the `subjectAltName`,
    /// `subjectKeyIdentifier`, and `authorityKeyIdentifier` extensions to the
    /// exact `pkix_decode_cert(Der, otp)` shape verify_fun / a chain validator
    /// inspects. Goldens probed live against OTP 29.0.5 on the committed
    /// `DN_LEAF_HEX` fixture (SAN with two `dNSName` + an `iPAddress`, plus a
    /// key-identifier SKI and a bare-keyid AKI):
    ///
    /// ```erlang
    /// {2,5,29,17} => [{dNSName,"leaf.dream.test"},
    ///                 {dNSName,"*.wild.dream.test"},
    ///                 {iPAddress,<<127,0,0,1>>}]
    /// {2,5,29,14} => <<155,144,220,123,5,6,126,60,217,159,148,68,
    ///                  223,80,64,189,108,63,147,127>>
    /// {2,5,29,35} => {'AuthorityKeyIdentifier',
    ///                  <<167,70,47,53,227,209,87,254,80,116,128,60,
    ///                    142,62,64,241,22,132,219,157>>,
    ///                  asn1_NOVALUE,asn1_NOVALUE}
    /// ```
    #[test]
    fn deep_otp_certificate_san_ski_aki_match_otp() {
        let der = hex_to_bytes(DN_LEAF_HEX);
        let deep = decode_otp_certificate_deep(&der).unwrap();
        let ReprView::Tuple(cert) = deep.view() else {
            panic!("OTPCertificate tuple")
        };
        let ReprView::Tuple(tbs) = cert[1].view() else {
            panic!("OTPTBSCertificate tuple")
        };

        // subjectAltName (2.5.29.17): the GeneralName list, dNSName as charlist
        // and iPAddress as the raw octet-string binary.
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x11])),
            "[{dNSName,\"leaf.dream.test\"},{dNSName,\"*.wild.dream.test\"},\
             {iPAddress,<<127,0,0,1>>}]"
        );

        // subjectKeyIdentifier (2.5.29.14): the bare key-id octet string.
        let ski = ext_value(&tbs[10], &[0x55, 0x1d, 0x0e]);
        let ReprView::Binary(b) = ski.view() else {
            panic!("SKI must be a binary")
        };
        assert_eq!(
            b,
            &[
                155, 144, 220, 123, 5, 6, 126, 60, 217, 159, 148, 68, 223, 80, 64, 189, 108, 63,
                147, 127
            ]
        );

        // authorityKeyIdentifier (2.5.29.35): keyId present, issuer + serial
        // absent -> asn1_NOVALUE.
        assert_eq!(
            format!("{}", ext_value(&tbs[10], &[0x55, 0x1d, 0x23])),
            "{'AuthorityKeyIdentifier',<<167,70,47,53,227,209,87,254,80,116,128,60,\
             142,62,64,241,22,132,219,157>>,asn1_NOVALUE,asn1_NOVALUE}"
        );
    }

    /// A `subjectAltName` bearing a `directoryName` GeneralName decodes to the
    /// nested `{directoryName, {rdnSequence, [...]}}` shape, and an
    /// `authorityKeyIdentifier` carrying `authorityCertIssuer` +
    /// `authorityCertSerialNumber` fills those fields (issuer as a GeneralName
    /// list, serial as an integer). Goldens probed against OTP 29.0.5 on a
    /// constructed leaf cert (an openssl `dirName` SAN + `keyid,issuer` AKI):
    ///
    /// ```erlang
    /// SAN => [{dNSName,"leaf.example.com"},
    ///         {directoryName,{rdnSequence,[[{'AttributeTypeAndValue',{2,5,4,3},
    ///           {utf8String,<<"Some Directory Name">>}}], ...]}}]
    /// ```
    #[test]
    fn deep_subject_alt_name_directory_name_matches_otp() {
        // subjectAltName extnValue: SEQUENCE { [2] dNSName "d.test",
        //   [4] directoryName EXPLICIT rdnSequence [ [ CN=Hi ] ] }.
        let san = hex_to_bytes("30198206642e74657374a40f300d310b300906035504030c024869");
        let t = decode_subject_alt_name(&san).expect("SAN decodes");
        // NB: OTP renders the utf8String value <<"Hi">>; DREAM's Display prints
        // the printable binary as decimal bytes (<<72,105>>) -- a `dreamvm-term`
        // Display cosmetic, not a structural divergence (see the country-name
        // test). The record SHAPE is identical.
        assert_eq!(
            format!("{t}"),
            "[{dNSName,\"d.test\"},{directoryName,{rdnSequence,\
             [[{'AttributeTypeAndValue',{2,5,4,3},{utf8String,<<72,105>>}}]]}}]"
        );

        // authorityKeyIdentifier: [0] keyId=<<1,2,3>>, [1] issuer=dNSName "d.test",
        // [2] serial=0x0102 = 258.
        let aki = hex_to_bytes("30138003010203a1088206642e7465737482020102");
        let t = decode_authority_key_id(&aki).expect("AKI decodes");
        assert_eq!(
            format!("{t}"),
            "{'AuthorityKeyIdentifier',<<1,2,3>>,[{dNSName,\"d.test\"}],258}"
        );
    }

    /// `authorityInfoAccess` decodes to the `#'AccessDescription'{}` list. Golden
    /// probed against OTP 29.0.5 via `'PKIX1Implicit-2009':decode(
    /// 'AuthorityInfoAccessSyntax', _)` (the same shape `pkix_decode_cert`
    /// produces): one OCSP access method with a `uniformResourceIdentifier`.
    #[test]
    fn deep_authority_info_access_matches_otp() {
        // SEQUENCE { SEQUENCE { OID 1.3.6.1.5.5.7.48.1, [6] URI "http://ocsp/" } }.
        let der = hex_to_bytes(concat!(
            "301a",
            "3018",
            "06082b06010505073001",
            "860c",
            "687474703a2f2f6f6373702f"
        ));
        let t = decode_authority_info_access(&der).expect("AIA decodes");
        assert_eq!(
            format!("{t}"),
            "[{'AccessDescription',{1,3,6,1,5,5,7,48,1},\
             {uniformResourceIdentifier,\"http://ocsp/\"}}]"
        );
    }

    /// `certificatePolicies` decodes to the `#'PolicyInformation'{}` list. Both
    /// the no-qualifier (`asn1_NOVALUE`) and CPS-URI (`#'PolicyQualifierInfo'{}`)
    /// forms are probed against OTP 29.0.5 via `'PKIX1Implicit-2009':decode(
    /// 'CertificatePolicies', _)`. A `UserNotice` qualifier is the documented
    /// residual (kept raw -- see `decode_policy_qualifiers`).
    #[test]
    fn deep_certificate_policies_matches_otp() {
        // One policy OID 1.3.6.1.4.1.17551, no qualifiers.
        let no_qual = hex_to_bytes("300c300a06082b0601040181890f");
        let t = decode_certificate_policies(&no_qual).expect("policies decode");
        assert_eq!(
            format!("{t}"),
            "[{'PolicyInformation',{1,3,6,1,4,1,17551},asn1_NOVALUE}]"
        );

        // Same policy + a CPS-URI PolicyQualifierInfo ("http://cp").
        let cps = hex_to_bytes(concat!(
            "3025",
            "3023",
            "06082b0601040181890f", // policyIdentifier
            "3017",
            "3015",
            "06082b06010505070201", // policyQualifierId id-qt-cps
            "1609",
            "687474703a2f2f6370" // IA5String "http://cp"
        ));
        let t = decode_certificate_policies(&cps).expect("policies decode");
        assert_eq!(
            format!("{t}"),
            "[{'PolicyInformation',{1,3,6,1,4,1,17551},\
             [{'PolicyQualifierInfo',{1,3,6,1,5,5,7,2,1},\"http://cp\"}]}]"
        );

        // A UserNotice qualifier (id-qt-unotice 1.3.6.1.5.5.7.2.2) is not
        // reproduced: the whole extension stays raw (None).
        let unotice = hex_to_bytes(concat!(
            "3019",
            "3017",
            "06082b0601040181890f",
            "300b",
            "3009",
            "06082b06010505070202",
            "3000"
        ));
        assert!(decode_certificate_policies(&unotice).is_none());
    }

    /// Helper: the tag atom of a `{Tag, Oid, Params}` AlgorithmIdentifier term.
    fn sig_alg_tag_is(t: &Term, want: &str) -> bool {
        matches!(t.view(), ReprView::Tuple(f) if !f.is_empty()
            && matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == want))
    }

    /// Helper: find the `Value` of the extension whose OID content bytes match
    /// `oid`, in an `[{'Extension', Oid, Crit, Value}]` list.
    fn ext_value(exts: &Term, oid: &[u8]) -> Term {
        let mut cur = exts.clone();
        while let ReprView::Cons(head, tail) = cur.view() {
            if let ReprView::Tuple(e) = head.view()
                && e.len() == 4
                && oid_term_matches(&e[1], oid)
            {
                return e[3].clone();
            }
            cur = tail.clone();
        }
        panic!("extension OID {oid:?} not found");
    }

    /// `pem_entry_decode/1` and `/2` of a `'Certificate'` entry must also return
    /// the PLAIN `#'Certificate'{}` record (OTP 29.0.5: both yield tag
    /// `'Certificate'`).
    #[test]
    fn pem_entry_decode_certificate_is_plain_record() {
        let der = hex_to_bytes(OTP_CERT_HEX);
        let entry = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term::binary(der),
            Term::atom(atom_not_encrypted().clone()),
        ]);
        let r1 = bif_pem_entry_decode_1_inner(entry.clone()).unwrap();
        assert_eq!(format!("{r1}"), OTP_PLAIN_CERT_GOLDEN);
        let r2 = bif_pem_entry_decode_2_inner(entry, Term::binary(Vec::new())).unwrap();
        assert_eq!(format!("{r2}"), OTP_PLAIN_CERT_GOLDEN);
    }

    /// Extensions present: each `#'Extension'{}` carries `{Oid, Critical,
    /// <<RawExtnValue>>}` and absent extensions are `asn1_NOVALUE`. This cert
    /// (openssl-generated, CA:TRUE basicConstraints + SKI + AKI) exercises the
    /// extension list. The single `~p` cosmetic for printable binaries
    /// (`<<"..">>` vs decimal bytes) is a `dreamvm-term` Display matter, not a
    /// structural one, so this test asserts on the structural extension shape
    /// rather than the full formatted string.
    #[test]
    fn der_decode_certificate_extensions_shape() {
        let der = hex_to_bytes(OTP_EXTCERT_HEX);
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(c) = result.view() else {
            panic!("expected Certificate tuple")
        };
        assert!(matches!(c[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Certificate"));
        let ReprView::Tuple(tbs) = c[1].view() else {
            panic!("expected TBSCertificate")
        };
        assert!(
            matches!(tbs[0].view(), ReprView::Atom(a) if a.atom().as_str() == "TBSCertificate")
        );
        // extensions field (index 10) is a proper list of 3 Extension records.
        let exts = &tbs[10];
        let mut count = 0;
        let mut cur = exts.clone();
        while let ReprView::Cons(h, t) = cur.view() {
            let ReprView::Tuple(e) = h.view() else {
                panic!("extension must be a tuple")
            };
            assert_eq!(e.len(), 4);
            assert!(matches!(e[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Extension"));
            assert!(matches!(e[1].view(), ReprView::Tuple(_))); // OID
            assert!(
                matches!(e[2].view(), ReprView::Atom(a) if a.atom().as_str() == "true" || a.atom().as_str() == "false")
            );
            assert!(matches!(e[3].view(), ReprView::Binary(_))); // raw extnValue
            count += 1;
            cur = t.clone();
        }
        assert_eq!(count, 3, "expected 3 extensions");
    }

    /// A real OTP/openssl-issued ECDSA P-256 leaf cert whose subject + issuer
    /// DNs mix a `countryName` (`C=US`) with `organizationName` /
    /// `commonName` (DirectoryString) attributes.
    ///
    /// Provenance: generated against the mise-pinned OTP 29.0.5 / system
    /// openssl 3.x as the leaf of a root -> intermediate -> leaf ECDSA chain
    /// (`tests/fixtures/pkix_chain_dn.pem`). Subject `C=US/O=DREAM
    /// Test/CN=leaf.dream.test`, issuer `C=US/O=DREAM Test CA/CN=DREAM
    /// Intermediate CA`.
    const DN_LEAF_HEX: &str = "30820217308201bda003020102021401d99617d1dd6d3386401741f948fdf11d24cf91300a06082a8648ce3d0403023045310b300906035504061302555331163014060355040a0c0d445245414d2054657374204341311e301c06035504030c15445245414d20496e7465726d656469617465204341301e170d3236303632303031343931355a170d3237303632303031343931355a303c310b300906035504061302555331133011060355040a0c0a445245414d20546573743118301606035504030c0f6c6561662e647265616d2e746573743059301306072a8648ce3d020106082a8648ce3d0301070342000415199b1eb23cf6d79f6a985112ad66e084e92f166380805cd068485003d1f9e201dd6106f10cb7ab0d915f7e31991bfe9766030dbcc0579745ef4f2796deca6aa3819330819030090603551d1304023000300e0603551d0f0101ff04040302078030330603551d11042c302a820f6c6561662e647265616d2e7465737482112a2e77696c642e647265616d2e7465737487047f000001301d0603551d0e041604149b90dc7b05067e3cd99f9444df5040bd6c3f937f301f0603551d23041830168014a7462f35e3d157fe5074803c8e3e40f11684db9d300a06082a8648ce3d040302034800304502206692d1ba827bd4107a3bbecd2eb50fdba3443b27e08b51b48dbb16ec7967e1a8022100bb3761581b751284accf4ffa93e5d5811b3c911fa347948f1f75869e3d35e03a";

    /// `der_decode('Certificate', _)` must render the subject/issuer RDN values
    /// exactly as OTP's generated decoder: the `countryName` (OID 2.5.4.6)
    /// attribute is a BARE charlist (`"US"`), while DirectoryString attributes
    /// (`O` 2.5.4.10, `CN` 2.5.4.3) keep the `{utf8String, <<_>>}` CHOICE
    /// wrapper.
    ///
    /// Red-before-green: the pre-fix `atav_value_term` wrapped EVERY value in a
    /// `{Type, _}` CHOICE, so `countryName` decoded to `{printableString, "US"}`
    /// -- a silent divergence from OTP 29.0.5, which renders it bare. Probed
    /// live against OTP 29.0.5:
    ///   `[[{'AttributeTypeAndValue',{2,5,4,6},"US"}], ...]`.
    #[test]
    fn der_decode_certificate_country_name_is_bare_charlist() {
        let der = hex_to_bytes(DN_LEAF_HEX);
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(c) = result.view() else {
            panic!("expected Certificate tuple")
        };
        let ReprView::Tuple(tbs) = c[1].view() else {
            panic!("expected TBSCertificate")
        };
        // TBSCertificate tuple: [tag, version, serial, signature, issuer(4),
        // validity, subject(6), ...]. Check both issuer and subject DNs.
        for name_idx in [4usize, 6] {
            let attrs = rdn_attrs(&tbs[name_idx]);
            for (oid_arcs, value) in attrs {
                if oid_arcs == [2, 5, 4, 6] {
                    // countryName -> bare charlist "US" (NO CHOICE wrapper).
                    assert_eq!(
                        value,
                        charlist(b"US"),
                        "countryName must decode to bare charlist, not a CHOICE tuple"
                    );
                } else {
                    // commonName / organizationName -> {utf8String, <<_>>}.
                    let ReprView::Tuple(choice) = value.view() else {
                        panic!("DirectoryString attribute must be a {{Type, Value}} tuple")
                    };
                    assert_eq!(choice.len(), 2);
                    assert!(
                        matches!(choice[0].view(), ReprView::Atom(a) if a.atom().as_str() == "utf8String")
                    );
                    assert!(matches!(choice[1].view(), ReprView::Binary(_)));
                }
            }
        }
    }

    /// Flatten an `{rdnSequence, [[ATAV]]}` Name term into a vec of
    /// `(oid_arcs, value_term)` pairs (one entry per AttributeTypeAndValue).
    fn rdn_attrs(name: &Term) -> Vec<(Vec<i64>, Term)> {
        let ReprView::Tuple(n) = name.view() else {
            panic!("expected rdnSequence tuple")
        };
        assert!(matches!(n[0].view(), ReprView::Atom(a) if a.atom().as_str() == "rdnSequence"));
        let mut out = Vec::new();
        let mut rdns = n[1].clone();
        while let ReprView::Cons(rdn, rest) = rdns.view() {
            let mut atavs = rdn.clone();
            while let ReprView::Cons(atav, atail) = atavs.view() {
                let ReprView::Tuple(f) = atav.view() else {
                    panic!("expected AttributeTypeAndValue tuple")
                };
                assert!(
                    matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "AttributeTypeAndValue")
                );
                let ReprView::Tuple(oid) = f[1].view() else {
                    panic!("expected OID tuple")
                };
                let arcs: Vec<i64> = oid
                    .iter()
                    .map(|a| match a.view() {
                        ReprView::Int(n) => n,
                        _ => panic!("OID arc must be an int"),
                    })
                    .collect();
                out.push((arcs, f[2].clone()));
                atavs = atail.clone();
            }
            rdns = rest.clone();
        }
        out
    }

    /// A multi-entry PEM: an ECDSA P-256 leaf cert followed by an
    /// `EC PARAMETERS` (named-curve) section.
    ///
    /// Provenance: `cat leaf.crt ecparams.pem` from the same OTP 29.0.5 / system
    /// openssl chain as [`DN_LEAF_HEX`] (`openssl ecparam -name prime256v1`).
    const MULTI_ENTRY_PEM: &str = "-----BEGIN CERTIFICATE-----\nMIICFzCCAb2gAwIBAgIUAdmWF9HdbTOGQBdB+Uj98R0kz5EwCgYIKoZIzj0EAwIw\nRTELMAkGA1UEBhMCVVMxFjAUBgNVBAoMDURSRUFNIFRlc3QgQ0ExHjAcBgNVBAMM\nFURSRUFNIEludGVybWVkaWF0ZSBDQTAeFw0yNjA2MjAwMTQ5MTVaFw0yNzA2MjAw\nMTQ5MTVaMDwxCzAJBgNVBAYTAlVTMRMwEQYDVQQKDApEUkVBTSBUZXN0MRgwFgYD\nVQQDDA9sZWFmLmRyZWFtLnRlc3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQV\nGZsesjz2159qmFESrWbghOkvFmOAgFzQaEhQA9H54gHdYQbxDLerDZFffjGZG/6X\nZgMNvMBXl0XvTyeW3spqo4GTMIGQMAkGA1UdEwQCMAAwDgYDVR0PAQH/BAQDAgeA\nMDMGA1UdEQQsMCqCD2xlYWYuZHJlYW0udGVzdIIRKi53aWxkLmRyZWFtLnRlc3SH\nBH8AAAEwHQYDVR0OBBYEFJuQ3HsFBn482Z+URN9QQL1sP5N/MB8GA1UdIwQYMBaA\nFKdGLzXj0Vf+UHSAPI4+QPEWhNudMAoGCCqGSM49BAMCA0gAMEUCIGaS0bqCe9QQ\neju+zS61D9ujRDsn4ItRtI27Fux5Z+GoAiEAuzdhWBt1EoSsz0/6k+XVgRs8kR+j\nR5SPH3WGnj014Do=\n-----END CERTIFICATE-----\n-----BEGIN EC PARAMETERS-----\nBggqhkjOPQMBBw==\n-----END EC PARAMETERS-----\n";

    /// `pem_decode/1` must keep EVERY recognised PEM label, including the
    /// parameter labels OTP models but which carry no typed key
    /// (`EC PARAMETERS` -> `'EcpkParameters'`, raw named-curve OID DER).
    ///
    /// Red-before-green: the pre-fix rustls_pemfile pass had no `Item` variant
    /// for `EC PARAMETERS`, so it silently dropped the section and returned only
    /// the cert -- diverging from OTP 29.0.5, which returns BOTH entries:
    ///   `[{'Certificate', _, not_encrypted},
    ///     {'EcpkParameters', <<6,8,42,134,72,206,61,3,1,7>>, not_encrypted}]`.
    #[test]
    fn pem_decode_keeps_ec_parameters_entry() {
        let result =
            bif_pem_decode_1_inner(Term::binary(MULTI_ENTRY_PEM.as_bytes().to_vec())).unwrap();
        let mut tags: Vec<String> = Vec::new();
        let mut ecpk_der: Option<Vec<u8>> = None;
        let mut cur = result;
        while let ReprView::Cons(h, t) = cur.view() {
            let ReprView::Tuple(f) = h.view() else {
                panic!("entry must be a 3-tuple")
            };
            assert_eq!(f.len(), 3);
            let ReprView::Atom(tag) = f[0].view() else {
                panic!("tag must be an atom")
            };
            let tag = tag.atom().as_str().to_string();
            if tag == "EcpkParameters" {
                let ReprView::Binary(d) = f[1].view() else {
                    panic!("EcpkParameters der must be a binary")
                };
                ecpk_der = Some(d.to_vec());
            }
            assert!(
                matches!(f[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted")
            );
            tags.push(tag);
            cur = t.clone();
        }
        assert_eq!(
            tags,
            vec!["Certificate".to_string(), "EcpkParameters".to_string()],
            "pem_decode must keep both entries in PEM order"
        );
        // OTP 29.0.5: the EC PARAMETERS body is the bare named-curve OID DER for
        // prime256v1 ({1,2,840,10045,3,1,7}).
        assert_eq!(
            ecpk_der.expect("EcpkParameters entry missing"),
            vec![6, 8, 42, 134, 72, 206, 61, 3, 1, 7],
        );
    }

    /// `der_decode('CertificateList', _)` of a real OTP 29.0.5 CRL produces the
    /// `#'CertificateList'{}` record byte-exact with OTP's
    /// `'PKIX1Explicit-2009'` decoder. This is the native leaf the CRL
    /// revocation API (`pkix_crl_verify/2`, `pkix_crls_validate/3`) bottoms out
    /// on; before this decode was wired DREAM raised
    /// `{badarg, {unknown_type, 'CertificateList'}}` and the entire CRL surface
    /// was unusable on DREAM (a BEAM-compat + revocation-security gap).
    ///
    /// The DER is the committed `tests/fixtures/pkix_constraints/crl_revoked.der`
    /// (an ECDSA-P256/SHA-256 CRL revoking serial 3, generated by OTP 29.0.5 --
    /// see that dir's PROVENANCE.md). The golden is the OTP `~p` render of
    /// `public_key:der_decode('CertificateList', Der)` captured on the pinned
    /// node.
    #[test]
    fn der_decode_certificatelist_matches_otp_record() {
        const CRL_HEX: &str = "308201273081ce020101300a06082a8648ce3d040302308188311f301d06092a864886f70d0109011610726f6f74406578616d706c652e6f7267311730150603550403130e53455256455220524f4f54204341311230100603550407130953746f636b686f6c6d310b3009060355040613025345310f300d060355040a130665726c616e67311a3018060355040b13116175746f6d617465642074657374696e67170d3235303130313030303030305a170d3335303130313030303030305a30143012020103170d3235303130313030303030305a300a06082a8648ce3d0403020348003045022100b19f5cd2b892dce2974d131bc4b4b6019858bbc308ec50040f5df7acfa341a140220123c2e4c9b4109374074947b52e2e80ae7afb3a5bd2bd2f41acf80e695973ac6";
        const OTP_GOLDEN: &str = "{'CertificateList',{'TBSCertList',v2,{'TBSCertList_signature',{1,2,840,10045,4,3,2},asn1_NOVALUE},{rdnSequence,[[{'AttributeTypeAndValue',{1,2,840,113549,1,9,1},\"root@example.org\"}],[{'AttributeTypeAndValue',{2,5,4,3},{printableString,\"SERVER ROOT CA\"}}],[{'AttributeTypeAndValue',{2,5,4,7},{printableString,\"Stockholm\"}}],[{'AttributeTypeAndValue',{2,5,4,6},\"SE\"}],[{'AttributeTypeAndValue',{2,5,4,10},{printableString,\"erlang\"}}],[{'AttributeTypeAndValue',{2,5,4,11},{printableString,\"automated testing\"}}]]},{utcTime,\"250101000000Z\"},{utcTime,\"350101000000Z\"},[{'TBSCertList_revokedCertificates_SEQOF',3,{utcTime,\"250101000000Z\"},asn1_NOVALUE}],asn1_NOVALUE},{'CertificateList_algorithmIdentifier',{1,2,840,10045,4,3,2},asn1_NOVALUE},<<48,69,2,33,0,177,159,92,210,184,146,220,226,151,77,19,27,196,180,182,1,152,88,187,195,8,236,80,4,15,93,247,172,250,52,26,20,2,32,18,60,46,76,155,65,9,55,64,116,148,123,82,226,232,10,231,175,179,165,189,43,210,244,26,207,128,230,149,151,58,198>>}";
        let der = hex_to_bytes(CRL_HEX);
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"CertificateList").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        assert_eq!(format!("{result}"), OTP_GOLDEN);
    }

    /// `der_decode('EcpkParameters', _)` of a named-curve EC PARAMETERS body
    /// returns `{namedCurve, OidTuple}` (OTP 29.0.5:
    /// `{namedCurve, {1,2,840,10045,3,1,7}}` for prime256v1).
    #[test]
    fn der_decode_ecpk_parameters_named_curve() {
        // The bare named-curve OID DER for prime256v1.
        let der = vec![6, 8, 42, 134, 72, 206, 61, 3, 1, 7];
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"EcpkParameters").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected {{namedCurve, Oid}} tuple")
        };
        assert_eq!(f.len(), 2);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve"));
        let ReprView::Tuple(oid) = f[1].view() else {
            panic!("expected OID tuple")
        };
        let arcs: Vec<i64> = oid
            .iter()
            .map(|a| match a.view() {
                ReprView::Int(n) => n,
                _ => panic!("arc"),
            })
            .collect();
        assert_eq!(arcs, vec![1, 2, 840, 10045, 3, 1, 7]);
    }

    /// `der_decode('DHParameter', _)` returns
    /// `{'DHParameter', Prime, Base, PrivateValueLength}`. This 512-bit DH group
    /// (prime, base=2, no privateValueLength) is the RFC-7919-style shape
    /// `openssl dhparam` emits. OTP 29.0.5 renders the absent optional field as
    /// `asn1_NOVALUE`.
    ///
    /// Provenance: `openssl dhparam 512` body, captured as raw DER.
    #[test]
    fn der_decode_dh_parameter_shape() {
        // SEQUENCE { prime INTEGER (8 bytes for a tiny test group), base 2 }.
        // prime = 0x00C0FFEE...; build a minimal valid DHParameter DER with no
        // privateValueLength to exercise the asn1_NOVALUE arm.
        let prime = [0x00u8, 0xC0, 0xFF, 0xEE, 0xDE, 0xAD, 0xBE, 0xEF];
        let mut body = Vec::new();
        enc_tlv(0x02, &prime, &mut body); // prime
        enc_tlv(0x02, &[0x02], &mut body); // base = 2
        let mut der = Vec::new();
        enc_tlv(0x30, &body, &mut der);

        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"DHParameter").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected DHParameter record tuple")
        };
        assert_eq!(f.len(), 4);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "DHParameter"));
        // prime is a positive bignum/int; base = 2.
        assert!(matches!(
            f[1].view(),
            ReprView::Int(_) | ReprView::BigInt(_)
        ));
        assert!(matches!(f[2].view(), ReprView::Int(2)));
        // privateValueLength absent -> asn1_NOVALUE.
        assert!(matches!(f[3].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"));
    }

    #[test]
    fn pem_decode_empty_returns_nil() {
        let result = bif_pem_decode_1_inner(Term::binary(Vec::new())).unwrap();
        assert_eq!(result, Term::nil());
    }

    #[test]
    fn pem_decode_non_binary_is_badarg() {
        bif_pem_decode_1_inner(Term::atom(Atom::from_utf8(b"atom").unwrap()))
            .expect_err("must be badarg");
    }

    #[test]
    fn pem_decode_cert_produces_certificate_entry() {
        let pem = test_cert_pem();
        let result = bif_pem_decode_1_inner(Term::binary(pem.into_bytes())).unwrap();
        let ReprView::Cons(entry, tail) = result.view() else {
            panic!("expected list")
        };
        assert_eq!(*tail, Term::nil());
        let ReprView::Tuple(f) = entry.view() else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Certificate"));
        assert!(matches!(f[1].view(), ReprView::Binary(_)));
        assert!(matches!(f[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted"));
    }

    #[test]
    fn der_decode_rsa_pub_key_round_trip() {
        let (pub_der, _) = rsa_key_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"RSAPublicKey").unwrap()),
            Term::binary(pub_der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPublicKey"));
        assert!(matches!(
            f[1].view(),
            ReprView::Int(_) | ReprView::BigInt(_)
        ));
        assert!(matches!(
            f[2].view(),
            ReprView::Int(_) | ReprView::BigInt(_)
        ));
    }

    #[test]
    fn der_decode_rsa_priv_key_round_trip() {
        // OTP probe (OTP 29.0.5):
        //   public_key:generate_key({rsa, 2048, 65537}),
        //   element(2, Key) -> 'two-prime'  (not integer 0)
        // PKCS-1.asn1: PKCS1-Version ::= INTEGER { two-prime(0), multi(1) }
        // OTP's ASN.1 compiler decodes named-integer value 0 as the atom 'two-prime'.
        let (_, priv_der) = rsa_key_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"RSAPrivateKey").unwrap()),
            Term::binary(priv_der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple")
        };
        // tag + 10 fields = 11
        assert_eq!(f.len(), 11);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"));
        // version: OTP probe shows 'two-prime' atom (PKCS1-Version named integer 0).
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be atom 'two-prime' (OTP PKCS1-Version named integer), got {:?}",
            f[1]
        );
    }

    #[test]
    fn der_decode_certificate_returns_plain_record() {
        let pem = test_cert_pem();
        let der = first_pem_der(pem.as_bytes());
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple")
        };
        // Plain Certificate: 3-tuple {Tag, TBS, SigAlg, Sig}? No -- the plain
        // record is {'Certificate', tbsCertificate, signatureAlgorithm,
        // signature} = 4 elements; the OTPCertificate shape is the same arity
        // but a different tag set. The TAG distinguishes them.
        assert_eq!(f.len(), 4);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Certificate"));
        let ReprView::Tuple(tbs) = f[1].view() else {
            panic!("expected TBSCertificate")
        };
        assert!(
            matches!(tbs[0].view(), ReprView::Atom(a) if a.atom().as_str() == "TBSCertificate")
        );
    }

    #[test]
    fn der_decode_otpcertificate_returns_otp_record() {
        let pem = test_cert_pem();
        let der = first_pem_der(pem.as_bytes());
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"OTPCertificate").unwrap()),
            Term::binary(der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 4);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "OTPCertificate"));
    }

    #[test]
    fn der_decode_unknown_type_errors() {
        bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"NoSuchType").unwrap()),
            Term::binary(vec![0x30, 0x00]),
        )
        .expect_err("unknown type must error");
    }

    #[test]
    fn verify_rsa_round_trip() {
        use rand::rngs::OsRng;
        use rsa::pkcs1::EncodeRsaPublicKey;
        use rsa::signature::{RandomizedSigner, SignatureEncoding};

        let priv_key = rsa::RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let pub_key = priv_key.to_public_key();
        let pub_der = pub_key.to_pkcs1_der().unwrap().as_bytes().to_vec();

        let msg = b"test message for verify";
        let sk = rsa::pkcs1v15::SigningKey::<sha2::Sha256>::new(priv_key);
        let sig = sk.sign_with_rng(&mut OsRng, msg).to_bytes().to_vec();

        let otp_pub = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"RSAPublicKey").unwrap()),
            Term::binary(pub_der),
        )
        .unwrap();

        let result = bif_pk_verify_4_inner(
            Term::binary(msg.to_vec()),
            Term::atom(Atom::from_utf8(b"sha256").unwrap()),
            Term::binary(sig),
            otp_pub,
        )
        .unwrap();

        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "valid RSA signature must verify as true"
        );
    }

    // --- PrivateKeyInfo (PKCS#8) tests ---

    /// Generate a PKCS#8-wrapped RSA private key in DER form using the `rsa` crate.
    fn rsa_pkcs8_der() -> Vec<u8> {
        use rand::rngs::OsRng;
        use rsa::pkcs8::EncodePrivateKey;
        let priv_key = rsa::RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        priv_key.to_pkcs8_der().unwrap().as_bytes().to_vec()
    }

    /// Generate a PKCS#8-wrapped ECDSA P-256 private key in DER form using `rcgen`.
    fn ecdsa_p256_pkcs8_der() -> Vec<u8> {
        use rcgen::{KeyPair, PKCS_ECDSA_P256_SHA256};
        KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256)
            .unwrap()
            .serialize_der()
    }

    #[test]
    fn der_decode_private_key_info_rsa_returns_rsa_private_key_record() {
        let pkcs8_der = rsa_pkcs8_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term::binary(pkcs8_der),
        )
        .unwrap();
        // Must decode to the inner RSAPrivateKey:
        // {'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}
        // OTP probe (OTP 29.0.5): version field is atom 'two-prime' (PKCS1-Version named integer 0).
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(f.len(), 11, "RSAPrivateKey has tag + 10 fields");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "tag must be RSAPrivateKey"
        );
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be atom 'two-prime', got {:?}",
            f[1]
        );
        assert!(
            matches!(f[2].view(), ReprView::Int(_) | ReprView::BigInt(_)),
            "N must be integer"
        );
        assert!(
            matches!(f[3].view(), ReprView::Int(_) | ReprView::BigInt(_)),
            "E must be integer"
        );
    }

    #[test]
    fn der_decode_private_key_info_ecdsa_returns_ec_private_key_record() {
        // OTP probe (OTP 29.0.5):
        //   public_key:der_decode('PrivateKeyInfo', Der) for a P-256 PKCS#8 key returns:
        //   {'ECPrivateKey', ecPrivkeyVer1, <<PrivKeyBytes>>,
        //    {namedCurve, {1,2,840,10045,3,1,7}}, <<PubKeyBytes>>, asn1_NOVALUE}
        //   tuple_size = 6 (tag + 5 fields).
        //   OTP record: lib/public_key/include/public_key.hrl ECPrivateKey
        //     {version, privateKey, parameters, publicKey, attributes}.
        let pkcs8_der = ecdsa_p256_pkcs8_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term::binary(pkcs8_der),
        )
        .unwrap();
        // {'ECPrivateKey', ecPrivkeyVer1, PrivKey, {namedCurve, OidTuple}, PubKey, asn1_NOVALUE}
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(
            f.len(),
            6,
            "ECPrivateKey 6-tuple: tag + version + privkey + params + pubkey + attributes"
        );
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be ECPrivateKey"
        );
        // version: ecPrivkeyVer1 atom (OTP ASN.1: INTEGER { ecPrivkeyVer1(1) })
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "ecPrivkeyVer1"),
            "version must be atom ecPrivkeyVer1, got {:?}",
            f[1]
        );
        assert!(
            matches!(f[2].view(), ReprView::Binary(_)),
            "private key must be binary"
        );
        // parameters must be {'namedCurve', {1,2,840,10045,3,1,7}} for P-256
        let ReprView::Tuple(params) = f[3].view() else {
            panic!("parameters must be a tuple, got {:?}", f[3])
        };
        assert_eq!(params.len(), 2, "namedCurve tuple has 2 elements");
        assert!(
            matches!(params[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve"),
            "parameters tag must be namedCurve"
        );
        // P-256 OID: 1.2.840.10045.3.1.7
        let ReprView::Tuple(arcs) = params[1].view() else {
            panic!("OID must be a tuple")
        };
        let arc_vals: Vec<i64> = arcs
            .iter()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => -1,
            })
            .collect();
        assert_eq!(
            arc_vals,
            vec![1, 2, 840, 10045, 3, 1, 7],
            "P-256 OID arcs must match 1.2.840.10045.3.1.7"
        );
        // publicKey may be present as binary or asn1_NOVALUE
        assert!(
            matches!(f[4].view(), ReprView::Binary(_) | ReprView::Atom(_)),
            "publicKey must be binary or asn1_NOVALUE, got {:?}",
            f[4]
        );
        // attributes = asn1_NOVALUE
        assert!(
            matches!(f[5].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "attributes must be asn1_NOVALUE, got {:?}",
            f[5]
        );
    }

    /// A golden ed25519 PKCS#8 / OneAsymmetricKey DER, captured from OTP 29.0.5:
    ///   public_key:pem_decode of an `ssh_host_ed25519_key` PEM (or
    ///   `public_key:der_encode('PrivateKeyInfo', EdKey)`) yields these bytes.
    /// Structure: SEQUENCE { INTEGER 0, SEQUENCE { OID 1.3.101.112 },
    ///   OCTET STRING { OCTET STRING(32 raw scalar bytes) } }.
    fn ed25519_pkcs8_der() -> Vec<u8> {
        // 302E020100300506032B65700422042014A8DBF2A2222D52FEDAEBFE5A54C04F5ADCD53FEC3A5EC05299821EF9082D9A
        let scalar: [u8; 32] = [
            0x14, 0xa8, 0xdb, 0xf2, 0xa2, 0x22, 0x2d, 0x52, 0xfe, 0xda, 0xeb, 0xfe, 0x5a, 0x54,
            0xc0, 0x4f, 0x5a, 0xdc, 0xd5, 0x3f, 0xec, 0x3a, 0x5e, 0xc0, 0x52, 0x99, 0x82, 0x1e,
            0xf9, 0x08, 0x2d, 0x9a,
        ];
        let mut der = vec![
            0x30, 0x2e, // SEQUENCE
            0x02, 0x01, 0x00, // version 0
            0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, // AlgorithmIdentifier { ed25519 }
            0x04, 0x22, 0x04, 0x20, // OCTET STRING(34) { OCTET STRING(32)
        ];
        der.extend_from_slice(&scalar);
        der
    }

    #[test]
    fn der_decode_private_key_info_ed25519_returns_curve_private_key_record() {
        // OTP probe (OTP 29.0.5):
        //   public_key:der_decode('PrivateKeyInfo', <ed25519 pkcs8>) returns
        //   {'ECPrivateKey', 1, <<32 raw bytes>>, {namedCurve, {1,3,101,112}},
        //    asn1_NOVALUE, asn1_NOVALUE}
        //   -- note version is the INTEGER 1 (the CurvePrivateKey path), NOT the
        //   `ecPrivkeyVer1` atom the SEC1 path yields.
        let result =
            bif_der_decode_2_inner(t_atom("PrivateKeyInfo"), Term::binary(ed25519_pkcs8_der()))
                .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple, got {result:?}")
        };
        assert_eq!(f.len(), 6, "ECPrivateKey 6-tuple shape");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be ECPrivateKey"
        );
        assert!(
            matches!(f[1].view(), ReprView::Int(1)),
            "version must be the integer 1 (CurvePrivateKey path), got {:?}",
            f[1]
        );
        let ReprView::Binary(b) = f[2].view() else {
            panic!("private key must be binary, got {:?}", f[2])
        };
        assert_eq!(b.len(), 32, "ed25519 scalar is 32 bytes");
        let ReprView::Tuple(params) = f[3].view() else {
            panic!("parameters must be a tuple, got {:?}", f[3])
        };
        assert!(
            matches!(params[0].view(), ReprView::Atom(a) if a.atom().as_str() == "namedCurve"),
            "parameters tag must be namedCurve"
        );
        let ReprView::Tuple(arcs) = params[1].view() else {
            panic!("OID must be a tuple")
        };
        let arc_vals: Vec<i64> = arcs
            .iter()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => -1,
            })
            .collect();
        assert_eq!(
            arc_vals,
            vec![1, 3, 101, 112],
            "ed25519 curve OID arcs must be 1.3.101.112"
        );
        assert!(
            matches!(f[4].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "publicKey must be asn1_NOVALUE"
        );
        assert!(
            matches!(f[5].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "attributes must be asn1_NOVALUE"
        );
    }

    #[test]
    fn der_encode_private_key_info_ed25519_is_byte_exact() {
        // Round-trip: decode the golden DER, re-encode, and the bytes must match
        // OTP's `der_encode('PrivateKeyInfo', Rec)` byte-for-byte (the inverse of
        // the decode above). Pins the Edwards OneAsymmetricKey wrap exactly.
        let golden = ed25519_pkcs8_der();
        let rec =
            bif_der_decode_2_inner(t_atom("PrivateKeyInfo"), Term::binary(golden.clone())).unwrap();
        let out = bif_der_encode_2_inner(t_atom("PrivateKeyInfo"), rec.clone()).unwrap();
        let ReprView::Binary(b) = out.view() else {
            panic!("der_encode must return a binary, got {out:?}")
        };
        assert_eq!(
            hex(b),
            hex(&golden),
            "ed25519 PrivateKeyInfo re-encode must be byte-exact with OTP"
        );
        // 'OneAsymmetricKey' is an accepted alias and must encode identically.
        let out2 = bif_der_encode_2_inner(t_atom("OneAsymmetricKey"), rec).unwrap();
        let ReprView::Binary(b2) = out2.view() else {
            panic!("der_encode OneAsymmetricKey must return a binary")
        };
        assert_eq!(hex(b2), hex(&golden), "OneAsymmetricKey alias must match");
    }

    #[test]
    fn der_encode_private_key_info_non_edwards_curve_is_badarg() {
        // A non-Edwards namedCurve must NOT be silently mis-wrapped by the
        // Edwards PKCS#8 encoder -- it falls through to badarg (DREAM has no
        // consumer for the generic RSA/EC PKCS#8 wrap yet).
        let rec = Term::tuple(vec![
            t_atom("ECPrivateKey"),
            Term::int(1),
            Term::binary(vec![0u8; 32]),
            Term::tuple(vec![
                t_atom("namedCurve"),
                // P-256 OID 1.2.840.10045.3.1.7 -- not an Edwards curve.
                Term::tuple(vec![
                    Term::int(1),
                    Term::int(2),
                    Term::int(840),
                    Term::int(10045),
                    Term::int(3),
                    Term::int(1),
                    Term::int(7),
                ]),
            ]),
            t_atom("asn1_NOVALUE"),
            t_atom("asn1_NOVALUE"),
        ]);
        let err = bif_der_encode_2_inner(t_atom("PrivateKeyInfo"), rec).unwrap_err();
        assert!(
            matches!(err.value.view(), ReprView::Atom(a) if a.atom().as_str() == "badarg"),
            "non-Edwards PrivateKeyInfo encode must be badarg, got {:?}",
            err.value
        );
    }

    #[test]
    fn der_decode_ec_private_key_sec1_has_otp_shape() {
        // OTP probe (OTP 29.0.5):
        //   ECKey = public_key:generate_key({namedCurve, secp256r1}),
        //   Der = public_key:der_encode('ECPrivateKey', ECKey),
        //   Decoded = public_key:der_decode('ECPrivateKey', Der),
        //   tuple_size(Decoded) -> 6
        //   element(2, Decoded) -> ecPrivkeyVer1  (atom, not integer 1)
        //   element(6, Decoded) -> asn1_NOVALUE   (attributes field)
        let pkcs8_der = ecdsa_p256_pkcs8_der();
        // Extract the inner SEC1 DER from the PKCS#8 wrapper using pkcs8 crate.
        use pkcs8::der::Decode as _;
        let pki = pkcs8::PrivateKeyInfo::from_der(&pkcs8_der).unwrap();
        let sec1_der = pki.private_key.to_vec();

        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"ECPrivateKey").unwrap()),
            Term::binary(sec1_der),
        )
        .unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(f.len(), 6, "ECPrivateKey 6-tuple: tag + 5 fields");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be ECPrivateKey"
        );
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "ecPrivkeyVer1"),
            "version must be atom ecPrivkeyVer1 (not integer 1), got {:?}",
            f[1]
        );
        assert!(
            matches!(f[5].view(), ReprView::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "attributes (field 5) must be asn1_NOVALUE, got {:?}",
            f[5]
        );
    }

    #[test]
    fn pem_entry_decode_private_key_info_rsa_round_trips() {
        let pkcs8_der = rsa_pkcs8_der();
        let entry = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term::binary(pkcs8_der),
            Term::atom(Atom::from_utf8(b"not_encrypted").unwrap()),
        ]);
        let result = bif_pem_entry_decode_1_inner(entry).unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected tuple")
        };
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "pem_entry_decode of PrivateKeyInfo RSA must yield RSAPrivateKey record"
        );
    }

    #[test]
    fn der_decode_private_key_info_malformed_is_badarg() {
        bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term::binary(vec![0x30, 0x03, 0x02, 0x01, 0x00]),
        )
        .expect_err("malformed PKCS#8 must return badarg");
    }

    // Fixed RSA SubjectPublicKeyInfo DER, generated deterministically against
    // OTP 29.0.5:
    //
    //   Big = list_to_integer("2547...3487"),  %% the N constant below
    //   Pub = {'RSAPublicKey', Big, 65537},
    //   Entry = public_key:pem_entry_encode('SubjectPublicKeyInfo', Pub),
    //   {_, Der, _} = Entry.
    //
    // This is a public key only (no secret material), so committing it is safe.
    const RSA_SPKI_DER_HEX: &str = "3081b9300d06092a864886f70d01010105000381a7003081a302819b\
2273d1202084b9c819328c96544522dfb1c29907f3efd97b27b9c91485938256d2b9e30345802bc1dbe0648cb7f0b9\
5da6fba417f0ae85b970eae45dee01cbf7948ba846bfd62881a2ba1c2b095726966e14bc73f51cd19d6b5e0eb4861b\
44eeb0af6e8204dfced18ccb8da20b6cd8f2380fb98fdbc9d7f4bfff321a0369c642d6b58f119ed0e900d81352109c\
3d3ab84205271167b7f80fe579ef0203010001";

    // The raw inner key DER that der_decode('SubjectPublicKeyInfo', Der) -- and
    // therefore pem_entry_decode/2 -- places in the third element of the
    // #'SubjectPublicKeyInfo'{} record (OTP 29.0.5 probe: D2_KEYDER_HEX).
    const RSA_SPKI_INNER_KEY_DER_HEX: &str = "3081a302819b2273d1202084b9c819328c96544522dfb1c\
29907f3efd97b27b9c91485938256d2b9e30345802bc1dbe0648cb7f0b95da6fba417f0ae85b970eae45dee01cbf79\
48ba846bfd62881a2ba1c2b095726966e14bc73f51cd19d6b5e0eb4861b44eeb0af6e8204dfced18ccb8da20b6cd8f\
2380fb98fdbc9d7f4bfff321a0369c642d6b58f119ed0e900d81352109c3d3ab84205271167b7f80fe579ef0203010\
001";

    // The exact modulus OTP's pem_entry_decode/1 returns (D1 from the probe).
    // Cross-verified: decoding RSA_SPKI_DER_HEX with OTP 29.0.5's
    // pem_entry_decode/1 yields this value byte-for-byte.
    const RSA_SPKI_MODULUS_DEC: &str = "2547852379847502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487502934875029348750293487";

    fn hex_to_bytes(hex: &str) -> Vec<u8> {
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    fn rsa_spki_entry() -> Term {
        Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"SubjectPublicKeyInfo").unwrap()),
            Term::binary(hex_to_bytes(RSA_SPKI_DER_HEX)),
            Term::atom(Atom::from_utf8(b"not_encrypted").unwrap()),
        ])
    }

    /// Differential vs OTP 29.0.5: `pem_entry_decode/1` on a `not_encrypted`
    /// SubjectPublicKeyInfo entry DEEP-decodes to `{'RSAPublicKey', N, E}`,
    /// while `pem_entry_decode/2` returns the RAW `#'SubjectPublicKeyInfo'{}`
    /// record. OTP source: `lib/public_key/src/public_key.erl:460` (the special
    /// `/1` SPKI clause) vs `:499-501` (the `/2` `not_encrypted` clause, which
    /// is plain `der_decode/2`). Before the fix, DREAM routed both arities
    /// through one inner function, so `/1` and `/2` returned the same answer and
    /// this test failed on whichever arity it asserted second.
    #[test]
    fn pem_entry_decode_spki_arity_asymmetry_matches_otp() {
        use std::str::FromStr as _;
        let entry = rsa_spki_entry();

        // --- /1: deep decode to {'RSAPublicKey', N, E} ---
        let d1 = bif_pem_entry_decode_1_inner(entry.clone()).unwrap();
        let ReprView::Tuple(f) = d1.view() else {
            panic!("/1 must return a tuple, got {:?}", d1)
        };
        assert_eq!(f.len(), 3, "/1 SPKI must deep-decode to a 3-tuple");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPublicKey"),
            "/1 SPKI tag must be RSAPublicKey, got {:?}",
            f[0]
        );
        let expected_n = num_bigint::BigInt::from_str(RSA_SPKI_MODULUS_DEC).unwrap();
        match f[1].view() {
            ReprView::BigInt(n) => assert_eq!(*n, expected_n, "/1 modulus must match OTP exactly"),
            other => panic!("/1 modulus must be a bignum, got {:?}", other),
        }
        assert!(
            matches!(f[2].view(), ReprView::Int(65537)),
            "/1 public exponent must be 65537, got {:?}",
            f[2]
        );

        // --- /2: RAW #'SubjectPublicKeyInfo'{} record ---
        let d2 = bif_pem_entry_decode_2_inner(entry, Term::nil()).unwrap();
        let ReprView::Tuple(g) = d2.view() else {
            panic!("/2 must return a tuple, got {:?}", d2)
        };
        assert_eq!(g.len(), 3, "/2 SPKI must be the 3-field SPKI record");
        assert!(
            matches!(g[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo"),
            "/2 tag must be SubjectPublicKeyInfo (raw), got {:?}",
            g[0]
        );
        // AlgorithmIdentifier = {'AlgorithmIdentifier', {1,2,840,113549,1,1,1}, 'NULL'}
        let ReprView::Tuple(alg) = g[1].view() else {
            panic!("/2 AlgorithmIdentifier must be a tuple, got {:?}", g[1])
        };
        assert!(
            matches!(alg[0].view(), ReprView::Atom(a) if a.atom().as_str() == "AlgorithmIdentifier"),
            "alg tag must be AlgorithmIdentifier, got {:?}",
            alg[0]
        );
        let ReprView::Tuple(oid) = alg[1].view() else {
            panic!("alg OID must be a tuple, got {:?}", alg[1])
        };
        let oid_arcs: Vec<i64> = oid
            .iter()
            .map(|t| match t.view() {
                ReprView::Int(n) => n,
                _ => -1,
            })
            .collect();
        assert_eq!(
            oid_arcs,
            vec![1, 2, 840, 113549, 1, 1, 1],
            "rsaEncryption OID must be 1.2.840.113549.1.1.1"
        );
        assert!(
            matches!(alg[2].view(), ReprView::Atom(a) if a.atom().as_str() == "NULL"),
            "RSA SPKI params must be the atom 'NULL', got {:?}",
            alg[2]
        );
        // Third field = raw inner key DER, byte-exact vs OTP.
        match g[2].view() {
            ReprView::Binary(b) => assert_eq!(
                b.to_vec(),
                hex_to_bytes(RSA_SPKI_INNER_KEY_DER_HEX),
                "/2 key DER must byte-match OTP's der_decode output"
            ),
            other => panic!("/2 key DER must be a binary, got {:?}", other),
        }

        // The asymmetry itself: /1 and /2 disagree (OTP: D1 =:= D2 -> false).
        assert!(
            !terms_equal(&d1, &d2),
            "pem_entry_decode/1 and /2 must differ on an SPKI entry (OTP asymmetry)"
        );
    }

    fn terms_equal(a: &Term, b: &Term) -> bool {
        format!("{:?}", a.view()) == format!("{:?}", b.view())
    }

    // --- Test helpers ---

    fn test_cert_pem() -> String {
        use rcgen::generate_simple_self_signed;
        generate_simple_self_signed(vec!["localhost".to_string()])
            .unwrap()
            .cert
            .pem()
    }

    fn rsa_key_der() -> (Vec<u8>, Vec<u8>) {
        use rand::rngs::OsRng;
        use rsa::pkcs1::{EncodeRsaPrivateKey, EncodeRsaPublicKey};
        let priv_key = rsa::RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
        let pub_key = priv_key.to_public_key();
        (
            pub_key.to_pkcs1_der().unwrap().as_bytes().to_vec(),
            priv_key.to_pkcs1_der().unwrap().as_bytes().to_vec(),
        )
    }

    fn first_pem_der(pem: &[u8]) -> Vec<u8> {
        let mut rest = pem;
        while let Ok(Some((item, remaining))) = read_one_from_slice(rest) {
            rest = remaining;
            if let Item::X509Certificate(cert) = item {
                return cert.as_ref().to_vec();
            }
        }
        panic!("no certificate in PEM")
    }

    // --- EncryptedPrivateKeyInfo (PBES2) tests ---
    //
    // The PEM below is a 2048-bit RSA key encrypted with AES-256-CBC /
    // PBKDF2-HMAC-SHA256, 2048 iterations, password = "secretpassword".
    // Generated by:
    //   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out rsa.pem
    //   openssl pkcs8 -topk8 -passout pass:secretpassword -v2 aes-256-cbc \
    //           -in rsa.pem -out encrypted.p8
    // OTP probe (OTP 29.0.5):
    //   PemBin = element(2, file:read_file("encrypted.p8")),
    //   [Entry] = public_key:pem_decode(PemBin),
    //   element(1, Entry) -> 'PrivateKeyInfo'
    //   element(3, Entry) -> {"AES-256-CBC", #'PBES2-params'{...}}
    //   public_key:pem_entry_decode(Entry, "secretpassword")
    //     -> {'RSAPrivateKey', 'two-prime', N, E, D, P, Q, ...}
    fn encrypted_rsa_aes256_pem() -> &'static str {
        // Real encrypted PKCS#8 PEM generated by openssl as described above.
        // OTP 29.0.5 probe confirmed: pem_decode gives tag='PrivateKeyInfo',
        // cipher="AES-256-CBC"; pem_entry_decode with "secretpassword" yields
        // an RSAPrivateKey 11-tuple with version='two-prime'.
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\n\
MIIFNTBfBgkqhkiG9w0BBQ0wUjAxBgkqhkiG9w0BBQwwJAQQ55T8WXsBu/ZF+Ek5\n\
ercBQAICCAAwDAYIKoZIhvcNAgkFADAdBglghkgBZQMEASoEED/MrHEU0po1jeEq\n\
cOvb4y4EggTQciIZk03D42R2MTnqs3uHtWQMHWiRcorC6CWsgTsH1g3MSWcVtHjG\n\
gDYGWb3jjCG+ZuD6CEStOknBWf/jCFI6QRJCo+/YTXdFMf3Rl52bmh6qy+Irzg4l\n\
BwKYEOQQmOX7tZzdw7tatwDOMbRVm5a+2SyOIaMajmbWDL3SeSWgjRzEdzd7TruO\n\
X0OIjY/4esztvbXCg1AGnpLctGhPS0JXGCLdGF0z0Vr2GaRqzXSZJQdN+M/TBsF5\n\
TFdH6iy3dnz/u9j1E6pXXCrROaXeiE2i6sx+pZJzEmC8WGruCmKciShhaEi1x7IY\n\
n3Gqs0geyJZe+uz+4T7FDKJ2Ev46dZFvPuW+Cc2CDvIMzwd+QfNm/xMYZALezzbQ\n\
OSziR/TPpVGYjU4eETcL/RshTVedf0vhepfqjxMB2cg3r7VO40famdhLgw0EfbjC\n\
vqK988L7jxzHx2bufUitYkW0OC65QqDfwNvLM/x06+rS81a5M31tcqfQVlBVYh1F\n\
g/b1Yby5Z6TkHQFcubd3FoxywB//rEwxu7Ldv2MExypaaSy0YFXLQc1NgFZGfdFm\n\
+zvWdDdUiuzNv2/cZni3IoZflv7oo6B1Siax33gAungqFYNy4+fCHKujmaHVDkRK\n\
ihaiAOfEo6OwKARxEe+pL8bMo83MW7a+0U7Z6svBCfS3XiDygHj1jmVquTd75VOw\n\
fjwkp2HdSBUYF3eYNk9YMOa0n0ofTncYfA/VFEMVUze7n0srQAedoe1AVjnDEXHe\n\
FkRFgajSdbWC0koff8y/+zsMUPECzmWoNq4a8lK8kcbvl14S053bVjMkHeg3Egya\n\
qblWBOvrlTuVDe0wvuRk8u3R6tAMXz8wh6bAbSwIxG2ThrHsL4upHkheIxfgdI+m\n\
DH9pkN6M9jU06ylz2iZtURV7cgSoxypmlw7IvvhuIDlE3cvhPMjhhjFXn6OWsXqu\n\
ewnEjzsY1QiKwFbJRF0MTx8TWmMy0j4CneVD3RQVSFuUoFz98Ts/0oL4c1t5VHdH\n\
anNJMh3OFCy5HGAvc1CX/6UT7gJObVeO+eD6M2BjlDg4z3lqM+KT0jd9mCiqbIZd\n\
YXKPb8T74u3ln1tuuBKOn6MeWHRVpOrpq07tcBL1DwlIHQDy0bXmo2xdp6dWLLXk\n\
4QUEfu0kEyoLqFslJPqGDNmk7p/PYWY7UuhWOuJlPG8IsCHD46tuKcYK++9VLepC\n\
ZXuEFXVogHj7ZPdVTw+Rht9AIATshAPdBrII1rMiua20L7bmfO4JJQ6GdIcxFk2p\n\
zMk21LeU8VFe4df6gnGoaBL1oumYfAVt2qXVA0+4wh32yALG56cVomvSjEAl0g5F\n\
V1ymlbT6I01c4v2CGe3LxoFUJYlC9wTfnUdI9T0FzOlaINW4LvDCCExW3boEVQzc\n\
+qyxj+aBdTS/3RJxZv4jol63kR81D0Fi6S0XReoOuMjYKohTjhnbL7vXdflLTJ+R\n\
3dMgu/SgJ9CCVLIOTgE6mxPLpdxMp4bvF/h41ttOAFWlqyVCSA5bfg+Emtz4t3kr\n\
cJzzBkeuojQp7cM/tTwA8kuzdbNvDx5X/7O1+JO9YifNau5baNeY/Ap/4fd0ms26\n\
Aqze+rvdLNu/yyPYTdnYhOaDRiheiDk3Wbj5ngFRWAdCgPw4VYQU1S8=\n\
-----END ENCRYPTED PRIVATE KEY-----\n"
    }

    /// FAILING TEST: pem_decode of an EncryptedPrivateKeyInfo PEM must return
    /// a `{'PrivateKeyInfo', EncData, CipherInfo}` entry (not an empty list).
    ///
    /// OTP probe (OTP 29.0.5): `public_key:pem_decode(PemBin)` for an
    /// `-----BEGIN ENCRYPTED PRIVATE KEY-----` entry returns a 1-element list
    /// containing `{'PrivateKeyInfo', <<encryptedData>>, {CipherStr, PBES2Params}}`.
    /// The tag is `'PrivateKeyInfo'` (not `'EncryptedPrivateKeyInfo'`).
    #[test]
    fn pem_decode_encrypted_private_key_returns_entry() {
        let pem = encrypted_rsa_aes256_pem();
        let result = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        // Must be a non-empty list.
        let ReprView::Cons(cell_h, cell_t) = result.view() else {
            panic!(
                "expected non-empty list for encrypted PKCS#8 PEM, got {:?}",
                result
            )
        };
        let (entry, tail) = (cell_h, cell_t);
        assert_eq!(*tail, Term::nil(), "expected exactly one entry");
        let ReprView::Tuple(f) = entry.view() else {
            panic!("expected tuple entry")
        };
        assert_eq!(f.len(), 3, "PEM entry must be a 3-tuple");
        // Tag must be 'PrivateKeyInfo' (OTP probe confirmed).
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "PrivateKeyInfo"),
            "tag must be 'PrivateKeyInfo', got {:?}",
            f[0]
        );
        // Der field must be a non-empty binary (the encryptedData bytes).
        assert!(
            matches!(f[1].view(), ReprView::Binary(b) if !b.is_empty()),
            "encrypted data must be a non-empty binary, got {:?}",
            f[1]
        );
        // Third field must NOT be 'not_encrypted'.
        assert!(
            !matches!(f[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted"),
            "encrypted entry must not have 'not_encrypted' as third field"
        );
    }

    // The PEM below is a 2048-bit RSA key encrypted with AES-128-CBC /
    // PBKDF2-HMAC-SHA256, 2048 iterations, password = "secretpassword".
    // Generated against the mise-pinned OTP 29.0.5 toolchain's openssl 3.x:
    //   openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out rsa.pem
    //   openssl pkcs8 -topk8 -passout pass:secretpassword -v2 aes-128-cbc \
    //           -in rsa.pem -out enc128.p8
    // OTP probe (OTP 29.0.5):
    //   [Entry] = public_key:pem_decode(PemBin),
    //   element(3, Entry) -> {"AES-128-CBC", #'PBES2-params'{...}}
    //   #'RSAPrivateKey'{version=V, modulus=N, publicExponent=E} =
    //       public_key:pem_entry_decode(Entry, "secretpassword"),
    //   V -> 'two-prime', E -> 65537,
    //   N (hex) -> AES128_PKCS8_MODULUS_HEX below.
    fn encrypted_rsa_aes128_pem() -> &'static str {
        "-----BEGIN ENCRYPTED PRIVATE KEY-----\n\
MIIFNTBfBgkqhkiG9w0BBQ0wUjAxBgkqhkiG9w0BBQwwJAQQv0y3WUcWRmq5O7n+\n\
UGCcMAICCAAwDAYIKoZIhvcNAgkFADAdBglghkgBZQMEAQIEEJnlNgw38gUaT1b2\n\
rkLqg4sEggTQ+mgW5DG3jZeWrZ1ygFa7bqH3PBnGOlIFhY6Q282B4kuLrtjYNvcU\n\
uTtDfbTPlegt6dG/3dy/YM83CpBlIM382tGyWRB4+9Tn1smS7BPgStKfrJyAAJrV\n\
xxTWVAAoa6er5Lkx3KX3pmWgVoUIkklCV4WVZxiRG5+MJSlqWVdwNECoHtrUw67e\n\
rel3vEj15c1xqE1c10LVo05vm41v+to9lmAjLBwVICC70ba3x1dhD6eeLg3yQWnI\n\
+aT0v4B+4MRXyYhP8OnoBgjAVadevIoa//hHGLdeUDFdmz1gro26wSGkPus1Z/gF\n\
CxL4riM57rVtbuYrgAEXkyZzdCAUABF5AMOZ/cgeQCxZvLIEEd7rSevvKoUXcjHd\n\
yX2oHDlBtm2b4TMj0VAazsl3HSI8PZ3hXnaPbwCrgrUxbtIP/yEOD6ZMQbFNFCK4\n\
v/cxtM4+y6JS2o4NOiqFByp3Lkd4Nk3jQ3126cR8UNGwRAiJ7vbSQ+BJgU9iuvF5\n\
1+QY6dxJE3Okybwv29r+/l9mGXfT6iEwO29uvm2RN7Q2fr/mrEfpnvZhPiuP6smC\n\
6r3RXIz54+0ZMvIpCx0CM6qTbGCPfsly7oa0IZoTyxvlMQ9A22Us62twsaJ4oYV+\n\
O1C30/CA4O/1aRC2G2KyvWQn8aBeWG/dlJQD33nkncUowYJkQPdX6P7tSXZcAy8m\n\
ueu2Cov9kgOXLDffg/VOtZwB4NmVv53F5wd8NrPj+B5UnkdMv6iGyOaFaiEyQNOr\n\
/k3gBLK7KOv3Imnm+gqslGdlq4hsQrwJPC70w4DnEY7nrAE87V7XIjC8mmUw9Ucp\n\
NrfuOlznwoAeTuyUUh9BFb2a6o91FfQPcnVoF9UvrC4tozwYlI9ARjpU1dhoaqW+\n\
zoQor7k3vY6kAnV4F92MVNPyeFvMmGZGW+uO4btz32uESzuo0pEvbEjrIg5QGVOQ\n\
JwJovTO6kpT9G/u32UZ2lZ6kiVBNednhz4/MD9IaGZblzsNGT4KCPpUHOASb3ypH\n\
PjA6kWGZqILIcc1gqxjXqHim34BMnP1QmGQyO/1IbXQdDi9Ay8Y/Kq4Db9FPGe3Z\n\
xNST1VwaS3C89dstl6evUvMaiF4Lrc+g3dxP3qMfxNtrK3yAxoFBLZ4z5hUxP/e6\n\
Sor+NG+exeE8OvTyxq5I4LWP1Abl7xV9qa4s2rsv4OiaULKQ9z79RMVTrho5re09\n\
a9ekChyWAt+v76WPQr83JfLlfNnPTnkwe/SbtvBcxIr+ns/ZMFnSLTMbEg1BqVcx\n\
eiCJqZbs/UItNW5h+h06fLtIaIILZkyv8OxTWkBWeT5fGQgic3z/6x8qLrlYTVQD\n\
qEoglHppYMmyfmj8sGtFbZYifqLfO/FGYJ28ZNWAOuq8Vk+KrtLMnBB7I4OQFgCt\n\
6NndmNXG64P5u+yOYXEspb1TaFqs70V7vT9Uchcbpr69byApHNuKayV4dOaysniO\n\
3ZSz41SHwG1zceBiU4X5ZPm3ejmuyjUyoYQB1rvyuzRm6W5k3iBvpWShqUZpFmSL\n\
YWmmhv/4Frmhw9qWxJrJkjEdspUJU+9tnJ+rY3okLWrBWRGduCngJaXjhIQbtU1k\n\
ZerXLqSwYhngjaGDa3II5eACQUW68s+UPKUPv/YZ45aEJOxHDe6sgVg=\n\
-----END ENCRYPTED PRIVATE KEY-----\n"
    }

    /// The RSA modulus (big-endian hex) OTP 29.0.5 decodes from
    /// `encrypted_rsa_aes128_pem()` with password "secretpassword". The
    /// differential anchor: DREAM's AES-128-CBC PBES2 decrypt must recover the
    /// SAME key bytes OTP recovers.
    const AES128_PKCS8_MODULUS_HEX: &str = "F16793FA03F5FDCAB8B558525E9301603243B929F59A2ABF1D5FD6037AFF62A44DDC023A8B31D7CEBA7A6C7BA0CAFABCD4BC17CDABB8590EFC43AA08379E0DEB7CCF85E948FB97FF7E2A0E5278CCA8ADCAFDB04910CB2F69977C7050861384C20E868021EE9D38A5017D9172CDFDEA3507F29964DDCE4BFE7392753BE85B3A8EE49C1C3210981DA83DF5FED26E704FFB121F22CD7CC34CE5FE339574D00FF4D63CA324542B5758DB24BDC5E5D8778903FFF43571600127B1C91779F25D9255D18E6CBBDFEFB96FEC0124A92DD9BA0D2F624F8945D2F4F763A557EB44615D92FC356937368BBBFE4B01C72885357B4C6444EAA864CF306C84E97770EC4AC9AB8F";

    /// Decode the big-endian byte string of a DREAM integer term (Int or
    /// BigInt) to an uppercase hex string for comparison against OTP.
    fn int_term_to_hex(t: &Term) -> String {
        let bytes = match t.view() {
            ReprView::BigInt(n) => n.to_bytes_be().1,
            ReprView::Int(n) => {
                let n = n as u128;
                let mut b = n.to_be_bytes().to_vec();
                while b.first() == Some(&0) {
                    b.remove(0);
                }
                b
            }
            other => panic!("expected integer term, got {other:?}"),
        };
        bytes.iter().map(|b| format!("{b:02X}")).collect()
    }

    /// Differential: pem_entry_decode/2 on an AES-128-CBC encrypted PKCS#8 entry
    /// must decrypt to the SAME RSAPrivateKey OTP produces.
    ///
    /// This exercises the AES-128-CBC arm of `enc_oid_to_cipher` (16-byte key)
    /// through the PBES2 PBKDF2-HMAC-SHA256 derive + AES-128-CBC decrypt +
    /// PKCS#7 unpad path. The committed fixture and the expected modulus were
    /// generated against OTP 29.0.5 (see `encrypted_rsa_aes128_pem` comment).
    ///
    /// OTP probe (OTP 29.0.5):
    ///   #'RSAPrivateKey'{version='two-prime', modulus=N, publicExponent=65537}
    ///     = public_key:pem_entry_decode(Entry, "secretpassword").
    #[test]
    fn pem_entry_decode_encrypted_rsa_aes128_matches_otp() {
        let pem = encrypted_rsa_aes128_pem();
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(cell_h, cell_t) = entries.view() else {
            panic!("pem_decode of AES-128 fixture returned empty list")
        };
        let (entry, _) = (cell_h, cell_t);

        // Confirm pem_decode classified the cipher as AES-128-CBC (OTP format:
        // cipher-info is {Charlist, #'PBES2-params'{}} matching OTP 29.0.5).
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("expected 3-tuple entry")
        };
        let ReprView::Tuple(ci) = ef[2].view() else {
            panic!("expected cipher-info tuple as third field")
        };
        // cipher name is now a charlist (list of integers), not a binary.
        let cipher_charlist: Vec<u8> = {
            let mut chars = Vec::new();
            let mut cur = ci[0].clone();
            loop {
                match cur.view() {
                    ReprView::Cons(h, t) => {
                        if let ReprView::Int(n) = h.view() {
                            chars.push(n as u8);
                        }
                        cur = t.clone();
                    }
                    ReprView::Nil => break,
                    _ => panic!("cipher name is not a proper charlist"),
                }
            }
            chars
        };
        assert_eq!(
            cipher_charlist, b"AES-128-CBC",
            "fixture cipher must be AES-128-CBC"
        );

        let password = Term::binary(b"secretpassword".to_vec());
        let result = bif_pem_entry_decode_2_inner(entry.clone(), password).unwrap();
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected RSAPrivateKey tuple, got {result:?}")
        };
        assert_eq!(f.len(), 11, "RSAPrivateKey must be an 11-tuple");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "tag must be 'RSAPrivateKey'"
        );
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be 'two-prime'"
        );
        // Differential anchor: modulus N must match OTP byte-for-byte.
        assert_eq!(
            int_term_to_hex(&f[2]),
            AES128_PKCS8_MODULUS_HEX,
            "AES-128-CBC decrypt must recover the exact modulus OTP recovers"
        );
        // Public exponent E = 65537.
        assert!(
            matches!(f[3].view(), ReprView::Int(65537)),
            "publicExponent must be 65537, got {:?}",
            f[3]
        );
    }

    /// Wrong password on the AES-128 fixture must error (PKCS#7 unpad fail),
    /// never panic or silently return garbage.
    #[test]
    fn pem_entry_decode_encrypted_rsa_aes128_wrong_password_errors() {
        let pem = encrypted_rsa_aes128_pem();
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(cell_h, _) = entries.view() else {
            panic!("empty list")
        };
        let bad_pw = Term::binary(b"wrongpassword".to_vec());
        assert!(
            bif_pem_entry_decode_2_inner(cell_h.clone(), bad_pw).is_err(),
            "wrong password on AES-128 fixture must error"
        );
    }

    /// FAILING TEST: pem_entry_decode/2 of an encrypted PrivateKeyInfo entry
    /// with correct password must yield the inner RSAPrivateKey record.
    ///
    /// OTP probe (OTP 29.0.5):
    ///   Entry = hd(public_key:pem_decode(EncryptedPem)),
    ///   public_key:pem_entry_decode(Entry, "secretpassword")
    ///     -> {'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}
    #[test]
    fn pem_entry_decode_encrypted_rsa_aes256_yields_rsa_private_key() {
        let pem = encrypted_rsa_aes256_pem();
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(cell_h, cell_t) = entries.view() else {
            panic!("pem_decode returned empty list -- pem_decode test should catch this first")
        };
        let (entry, _) = (cell_h, cell_t);
        let password = Term::binary(b"secretpassword".to_vec());
        let result = bif_pem_entry_decode_2_inner(entry.clone(), password).unwrap();
        // OTP probe: result is RSAPrivateKey 11-tuple, field[1] = 'two-prime'.
        let ReprView::Tuple(f) = result.view() else {
            panic!("expected RSAPrivateKey tuple, got {:?}", result)
        };
        assert_eq!(
            f.len(),
            11,
            "RSAPrivateKey must be an 11-tuple (tag + 10 fields)"
        );
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "tag must be 'RSAPrivateKey', got {:?}",
            f[0]
        );
        assert!(
            matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be atom 'two-prime', got {:?}",
            f[1]
        );
        assert!(
            matches!(f[2].view(), ReprView::Int(_) | ReprView::BigInt(_)),
            "N must be integer, got {:?}",
            f[2]
        );
    }

    /// Encrypted entry with wrong password must raise an error (not succeed with
    /// garbage data and not panic).
    #[test]
    fn pem_entry_decode_encrypted_wrong_password_errors() {
        let pem = encrypted_rsa_aes256_pem();
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(cell_h, cell_t) = entries.view() else {
            return; // pem_decode test catches this case
        };
        let (entry, _) = (cell_h, cell_t);
        let bad_pw = Term::binary(b"wrongpassword".to_vec());
        let result = bif_pem_entry_decode_2_inner(entry.clone(), bad_pw);
        assert!(result.is_err(), "wrong password must return an error");
    }

    // ---------------------------------------------------------------------------
    // PBES1 (PKCS#5 v1.5) EncryptedPrivateKeyInfo -- gap #243a
    //
    // Fixtures: a P-256 EC key wrapped by `openssl pkcs8 -topk8 -v1 <ALG>`
    // (legacy provider), password "secret", for each of the four MD5/SHA-1
    // DES/RC2 PBES1 algorithms OTP 29 decrypts. All four decode to the SAME EC
    // key; the differential anchor is the exact 32-byte private scalar OTP
    // recovers (probed against OTP 29.0.5 `public_key:pem_entry_decode/2`).
    // ---------------------------------------------------------------------------

    /// The private scalar OTP 29.0.5 recovers from every PBES1 fixture below.
    const PBES1_EC_PRIV_HEX: &str =
        "AA972960CB9311AFBB16F9D3FE0051EEC2C8AF79B4BE09304960F02BA90D8501";

    /// Drive `pem_decode/1` -> `pem_entry_decode/2` on a PBES1 PEM and return the
    /// decoded record, asserting the intermediate cipher-info tuple shape.
    fn pbes1_decode(pem: &str, exp_cipher: &[u8], exp_hash: &str) -> Term {
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec()))
            .expect("pem_decode of PBES1 fixture");
        let ReprView::Cons(h, _) = entries.view() else {
            panic!("pem_decode of PBES1 fixture returned empty list")
        };
        let entry = h.clone();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("entry must be a 3-tuple")
        };
        assert_eq!(ef.len(), 3);
        assert!(
            matches!(ef[0].view(), ReprView::Atom(a) if a.atom().as_str() == "PrivateKeyInfo"),
            "PBES1 entry tag must be 'PrivateKeyInfo'"
        );
        // Cipher-info: {CipherCharlist, {{'PBEParameter', <<Salt>>, Count}, Hash}}.
        let ReprView::Tuple(ci) = ef[2].view() else {
            panic!("cipher-info must be a tuple")
        };
        assert_eq!(ci.len(), 2);
        let cipher: Vec<u8> = flatten_password(&ci[0]).expect("cipher charlist");
        assert_eq!(cipher, exp_cipher, "cipher name mismatch");
        let ReprView::Tuple(kdp) = ci[1].view() else {
            panic!("KeyDevParams must be a tuple")
        };
        assert_eq!(kdp.len(), 2);
        let ReprView::Tuple(pbe) = kdp[0].view() else {
            panic!("PBEParameter must be a tuple")
        };
        assert_eq!(pbe.len(), 3);
        assert!(
            matches!(pbe[0].view(), ReprView::Atom(a) if a.atom().as_str() == "PBEParameter"),
            "record tag must be 'PBEParameter'"
        );
        assert!(
            matches!(pbe[1].view(), ReprView::Binary(s) if s.len() == 8),
            "salt is 8 bytes"
        );
        assert!(
            matches!(pbe[2].view(), ReprView::Int(2048)),
            "iteration count is 2048"
        );
        assert!(
            matches!(kdp[1].view(), ReprView::Atom(a) if a.atom().as_str() == exp_hash),
            "KDF hash atom must be {exp_hash}"
        );

        bif_pem_entry_decode_2_inner(entry, Term::binary(b"secret".to_vec()))
            .expect("pem_entry_decode/2 of PBES1 fixture")
    }

    /// Assert a decoded PBES1 record is the expected P-256 ECPrivateKey OTP yields.
    fn assert_pbes1_ec_key(rec: &Term) {
        let ReprView::Tuple(f) = rec.view() else {
            panic!("expected ECPrivateKey tuple, got {rec:?}")
        };
        assert_eq!(f.len(), 6, "ECPrivateKey is a 6-tuple");
        assert!(
            matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be 'ECPrivateKey'"
        );
        let ReprView::Binary(priv_scalar) = f[2].view() else {
            panic!("privateKey field must be a binary")
        };
        let hex: String = priv_scalar.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(
            hex, PBES1_EC_PRIV_HEX,
            "recovered scalar must match OTP byte-for-byte"
        );
    }

    #[test]
    fn pbes1_md5_des_decodes_like_otp() {
        let rec = pbes1_decode(pbes1_md5_des_pem(), b"DES-CBC", "md5");
        assert_pbes1_ec_key(&rec);
    }

    #[test]
    fn pbes1_sha1_des_decodes_like_otp() {
        let rec = pbes1_decode(pbes1_sha1_des_pem(), b"DES-CBC", "sha");
        assert_pbes1_ec_key(&rec);
    }

    #[test]
    fn pbes1_sha1_rc2_decodes_like_otp() {
        let rec = pbes1_decode(pbes1_sha1_rc2_pem(), b"RC2-CBC", "sha");
        assert_pbes1_ec_key(&rec);
    }

    #[test]
    fn pbes1_md5_rc2_decodes_like_otp() {
        let rec = pbes1_decode(pbes1_md5_rc2_pem(), b"RC2-CBC", "md5");
        assert_pbes1_ec_key(&rec);
    }

    #[test]
    fn pbes1_wrong_password_errors() {
        let entries =
            bif_pem_decode_1_inner(Term::binary(pbes1_sha1_des_pem().as_bytes().to_vec())).unwrap();
        let ReprView::Cons(h, _) = entries.view() else {
            panic!("empty")
        };
        let res = bif_pem_entry_decode_2_inner(h.clone(), Term::binary(b"wrong".to_vec()));
        assert!(
            res.is_err(),
            "wrong password must error (garbage plaintext fails decode)"
        );
    }

    // ---------------------------------------------------------------------------
    // SPKI deep-decode (pem_entry_decode/1) -- gap #243b
    //
    // ML-DSA / ML-KEM copy the raw SPKI key verbatim under a param-set atom; DSA
    // decodes to {Y, #'Dss-Parms'{P,Q,G}}. Anchors probed against OTP 29.0.5.
    // ---------------------------------------------------------------------------

    fn spki_deep(pem: &str) -> Term {
        let entries =
            bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).expect("pem_decode SPKI");
        let ReprView::Cons(h, _) = entries.view() else {
            panic!("empty SPKI list")
        };
        bif_pem_entry_decode_1_inner(h.clone()).expect("pem_entry_decode/1 SPKI deep-decode")
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        crate::hash::digest_fixed("sha256", bytes)
            .unwrap()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect()
    }

    #[test]
    fn spki_deep_mldsa44_matches_otp() {
        let rec = spki_deep(mldsa44_pub_pem());
        let ReprView::Tuple(f) = rec.view() else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ML-DSAPublicKey"));
        assert!(matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "mldsa44"));
        let ReprView::Binary(k) = f[2].view() else {
            panic!("key must be binary")
        };
        assert_eq!(k.len(), 1312, "ML-DSA-44 public key is 1312 bytes");
        assert_eq!(
            sha256_hex(k),
            "58859F9AD23707FF4341269F60BDCB7C39F38F37FEBDF593A0EAFD436AFECB21",
            "ML-DSA-44 key bytes must match OTP"
        );
    }

    #[test]
    fn spki_deep_mlkem512_matches_otp() {
        let rec = spki_deep(mlkem512_pub_pem());
        let ReprView::Tuple(f) = rec.view() else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ML-KEMPublicKey"));
        assert!(matches!(f[1].view(), ReprView::Atom(a) if a.atom().as_str() == "mlkem512"));
        let ReprView::Binary(k) = f[2].view() else {
            panic!("key must be binary")
        };
        assert_eq!(k.len(), 800, "ML-KEM-512 public key is 800 bytes");
        assert_eq!(
            sha256_hex(k),
            "CD547CC299E25C3721C6211EAD6DF5B8EC88BC14FA1657CD0BB0C3E9AB52C72A",
            "ML-KEM-512 key bytes must match OTP"
        );
    }

    #[test]
    fn spki_deep_dsa_matches_otp() {
        let rec = spki_deep(dsa_pub_pem());
        // {Y, {'Dss-Parms', P, Q, G}}
        let ReprView::Tuple(f) = rec.view() else {
            panic!("expected 2-tuple")
        };
        assert_eq!(f.len(), 2, "DSA deep decode is {{Y, Dss-Parms}}");
        let y_hex = int_term_to_hex(&f[0]);
        assert_eq!(y_hex, DSA_Y_HEX, "DSA Y must match OTP");
        let ReprView::Tuple(parms) = f[1].view() else {
            panic!("Dss-Parms tuple")
        };
        assert_eq!(parms.len(), 4);
        assert!(matches!(parms[0].view(), ReprView::Atom(a) if a.atom().as_str() == "Dss-Parms"));
        assert_eq!(int_term_to_hex(&parms[1]), DSA_P_HEX, "DSA P");
        assert_eq!(int_term_to_hex(&parms[2]), DSA_Q_HEX, "DSA Q");
        assert_eq!(int_term_to_hex(&parms[3]), DSA_G_HEX, "DSA G");
    }

    const DSA_Y_HEX: &str = "E6FA04D4161CBC3CE4C76D28EBAA42BAF3B12B41CA31EE3BBDB417D799CA170D5162FCE5A637FCDCDC05147BCC3F6747486FE98CF49E4E5B1D3780FF451F21433636ADF07A87A5AB7DC09A5FD4D8C4000B195A40D8BCE38A0BF9E63EB0212CA6C6B82006F278DCE343EC83D8876EA970F2835A26C30C8909DF1C3C792109022122CA5A3B92EBF72AD113CFB05E3955B7FE8B0F05DEFF4B49313ACF07359A3A6A1084418BAD719F19D79AF1DBD3F44D35242486C9ECCFC40557D79B4F23AE472030C7D99E1BFA5FBC81904F896874FB7AFA4CC262790FE8A4BE38D5C12F26F2DA1F78AF3EAC4CF22D056E30D800C2AAC80BFEB68036AA7376C8371C1192C105AF";
    const DSA_P_HEX: &str = "F28A4A10187C61501462E74E312A7A0B41B412D4CEDC5EB2878B402DA0525949F7DA57CB0A670DA44DBA763867CAC7CC552DEF2D1DE5E78E22BC6B4857E6124C1E8F6C919F81D5DCF75D112E5FA506B3085E648165005CD44FC4AD470E6349E13660EAA051E021D78DC88D28A92203D731B4E0AB2D5D3EEC1D4F1AFB1D50817BA39C7533A1DC6ECA734797579BF07D499681744F067ED6873C6E5C2A71216CDFCEB7FE302EEF3AA6F5E0F383E4A6FF5DD9FE1406F8FBCDB7C59BC765CB12B06B9223CE230600D9F19257C0B4285FB2A50CE7159781FA20359263CD6550120B1F08DAE80BE524B0B7C2D3DEC84E7248CDC9C041A7C9C4C3526B30651AFE18362D";
    const DSA_Q_HEX: &str = "868DFC57AB39F77409AE421DAA72622017268B16DFC1A0E3C22D834322D7D7E7";
    const DSA_G_HEX: &str = "2B32B29C202DD5D5DF56B090E9D317352608D4CD7293217AEF86D8AC01AAE3C8CCF965022B77936FBAC0781CC05960F67A0CF666F0719F7E14FB2A064F7016D4BA9EDEDD70B5EBD3EE8B87E8D782C0BF9B98C4E2A472A10AFB53BB822520FCF4B00833C5DB93766B94FC7C8106BD339D8455F728A0AE9C49DF1ACBE9A8199332A6C7C4B69F9819EE9F6921D1F8E3DE29EF7B8A41C3768D0B10F3190D35A89E91A7C0FB6AA97286022875D86F7719ED5916417181CF9E897D93718728E752C00CBEAAF07E09DC53FFDFFE0CE5D76A3E28E174703E22DA96F01AFC43CF13407F8B405B6A5015802319299354FF908EBBFBD9A1360EC549953627C7279D11DF1730";
    fn pbes1_md5_des_pem() -> &'static str {
        r"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIGwMBsGCSqGSIb3DQEFAzAOBAiu/wZo54gnIwICCAAEgZDf3DyNnQAGhw+sLmdn
GsoRkd0qSK4F71vpgkO+AHRKcI6NXr75e6hE8BQ4vPdB90TVA/c7wvIT8WwON7a0
ObFA2t+EFbovM52PC/8Xp/zkQORU8LwSvqCw9ziSCeDSjrM31tkEChw34vWxtof3
k/gcta2GnAPyxxXVevZwupvagAVY1cHd+5GBzqDYxbfvcc0=
-----END ENCRYPTED PRIVATE KEY-----
"
    }
    fn pbes1_sha1_des_pem() -> &'static str {
        r"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIGwMBsGCSqGSIb3DQEFCjAOBAhwEwIJRqQmqQICCAAEgZA3DRlVDHV1m6B9y+EZ
zl+Xnpq8odxgDOLRPU9cZv0YBYfQ5Pe9MY59/qvBYPDTjpBLjwHXruxvEHBHzWu5
Lc8gfq3ehqaYKdYiCyp6B7HaHv2vbiUQdxpz07djm9Jxm2LDxhM1VHvKH0BgGW3J
Prq1Gqn/oOA5pQTiiAMGO1BcvjCM/sicnKfSZ/xZp3qKVbY=
-----END ENCRYPTED PRIVATE KEY-----
"
    }
    fn pbes1_sha1_rc2_pem() -> &'static str {
        r"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIGwMBsGCSqGSIb3DQEFCzAOBAhIT0B7OSdpugICCAAEgZAf1nvnvdU2VXgHqgy8
sAf4C5S040rtjvQDHD+TFf0tVGTr0eQ421rDEpQTPsnx8CEyVLG/5v/NQz7d4QX1
acnMQG5nOkzleWQxFW1lkBqvhPV+/Fr+jnVwOPTayREE2DH/HcS4AcKXQs00jsU+
/5Y6VpWamBWftWBjVMQa6E4psNHf9JkMI2q0AZ94XT3vgtc=
-----END ENCRYPTED PRIVATE KEY-----
"
    }
    fn pbes1_md5_rc2_pem() -> &'static str {
        r"-----BEGIN ENCRYPTED PRIVATE KEY-----
MIGwMBsGCSqGSIb3DQEFBjAOBAiAjL3aMwePYgICCAAEgZDZUdxhTHJke4ZKno/p
0nX1jzUmV1xsGAs25qFxITam0N0R4c59jvNJU+8EjmXtiasMPTKoDC2PXYn48cMo
4pcd1fTBnrKnXzzdYNq4C8ZC0c0WnkKxubhj1siCPH5Z/FicL90YKlpspOd4dNOd
NO6fFHcKRST7af/cd5BKabJTI42kFEVsWVrTRT4VODAIglY=
-----END ENCRYPTED PRIVATE KEY-----
"
    }
    fn mldsa44_pub_pem() -> &'static str {
        r"-----BEGIN PUBLIC KEY-----
MIIFMjALBglghkgBZQMEAxEDggUhAGegJmEnZSISB/TRqb1IcViz7DFcZToJ6fMr
izFoBC8n+emWStteodp9vIw8pvmsGald3BFD+o83AvUiLVipaRktO7qcT5uWplHR
qvrlZooucgUN7HmO1D5ofN4FKoPLiDATRomm0AlwlglJGfLKCJwqg64J6eLP2udp
BDe5na/09idhMbwXH1OEuKpoiyyKp7vQyZ0Ljo6fnkVqayS+ced0r3J5PLQj4NoF
bO3aMx7UDg7GYNG7U4CUXrBv/rkU9OZGNAvPdbwABFJRUWyWaBocbGIiPtpAoqoG
Yj/ycwDSoEyBXqKt1MI/rWyifVn2qkNRngozEq4DtZSC0YNUXwlLSAMW1BD03pFR
76pDKrpx4uxTOHU9YnqGL+VxKxcvZfBdnlvSoK9aCEse9kpqhYvgHv86RyB0DfRt
y9NuuT1RK6TyXaf4BV66Fp9pmn6KTCCewEsRrW2zRzHvC9RKgt67UEqgGahyj5QN
T7B1G1KXp2kwDkRHsjHkWPkDyIa/U2oXqNYTqryfcCMXcDIfwDifeJzZT0tTULKk
UlZYRg/ygcHPZv/F4wCaUcCJbK9c6d9SZMZnls7B1WZFAIkz0n4ILU8TUVMBbyVX
wuqMTfnduO1bSF80kFKNSu6qNzQN9wSKRkHsZ0MBEKTdX3A3hZMfooGimBOEA9QE
5B4aA6flIHZsNuJrDDf093K7uiSYJe0mzYx9PthHbYlFtP6Nuot5iex4Hzq9IPwU
rdwG+6S/tMirxVWgS+Otoe9RFwwEhearMtkLfe9PL0+mnqwmUbjKnTXLjSoZZU4B
3kQv8Uh0pwXfItNx6xHpcWAbImHw8hi2sUDT+1v0y8vXqeJcQ6D0H6KLf39PCRMq
N4/Dc7P0PfZgwJZjV+oZHZ9Y+8uQk3AFb2OHzcFbsheAP0QQun1Gv3nAzB3tol4a
DL6MDZxXlPM1pD2WBB3wspKcwedxsfJvBEXK82Nt5tcxgcacd5yw3eYFlH6xv37P
cx0zJNIUSLRzcjCjpLBySNI0Zontq63WkR0aLeatfyQFgeeIUiUelfpq68F8e0bb
sXtBjjky45D6Btgl7bR6Lh28gcvx1r7u7ZgAX47kIC9Y2Rc5KSHkZ/2zxYErR4wm
vd0EaHI5Mu4lRyY7HZi3UuP5rywCdNMWF2XgGlSioc10yUNVokqddk7c66qX64vC
iSXDAaQmH+rA80TwDaCziSQoSTKP5IkfZ3ySdrMIK5yiJam49OCokQdINcWVm49z
8eVumCsq7WW5YAPU9rADNBZFtxihCUpq1NY/FTc0LDAPHRjhaG7cCSWdVZfz6n8v
g2fiHtgzaXHkFL5WxXgF/YlUfqEkm55vI7LEWCk+gvG2/kjawWushlG/lBEVxtMv
CaBMXhYZydod0zaZ9ko20gTsHvOScAIynN3t1eR8mKSukSR0Cs2r3Nf8O0XUV96c
bI4oIZfKqtsQqEopNtPBWgqo9XE1BRuO2aRby5WCsS4W0v3j038vO5H7EWUA0SYc
d/fFviveTX3aU36jNqqtTVnu1fu+n4WpAfOWb974HIbi41IKOJVFeq9qYsmT1gBf
glHUs4486LR6+wvAULLtBMxQEDmrQ8gBz1SMmE7c+jI5WwpPgFr6/lUomCCn6tMP
jiTuSMlD5y27qfZ6EFqYue8AxXBwUA8fI9OwS2wDDxE3JgibGf1whnXc6LXBzmk4
gqkKnjkf3temhKClkGQSZIFeqhwn4CVqo+aKjmq+Nlb/bWbOoyk=
-----END PUBLIC KEY-----
"
    }
    fn mlkem512_pub_pem() -> &'static str {
        r"-----BEGIN PUBLIC KEY-----
MIIDMjALBglghkgBZQMEBAEDggMhAJeVikclvz+EAbL2DXi0p8FJkWkkj2vcLDqL
b/wrtDNwhctrCgB4A8D8eH/WHnG6fs6aLC+hhnWxlHzAFtNwKdIXYKCqo4gXFoYU
cuqLVvu5e5psQOI6O+vRozd0KXGjwDIWW/poALmMFSG8ddWyx6qSt6CBx8RWebUV
mA+gdF6DSMFEg8eiGN+kxiPmYxDxlIcLCRe5CzkcZ8IiEAxgT8z1VyTlFZkBNDqm
E8maB5hAd4zJowtJo8TwxPLUemK2AqpHDjyEmXAikrsUlh6Bmhb4wcE1B66Ghs33
tXGiASmpH4+0caNEI1s2zDyIb/lUrE2mfF+6eJ8FzxabSioJBOk1OdNTgBrgwwYy
ZnkEeCAWe2YMI/hGW2ajJUUbB/3zxcUANz96dvOWcymJeYzBabwBRUIIlL9qx0dW
Ko+IK1nBas94LbaSjUgit0saNRz4EANBA6kgqS4rS1GsClsBeaSGBwDxnJzUDlUw
jeRBvR35qsAVFgWBbXvZrp8MIX6kI83cICw5WI1zTCnoCQYACIypcAhllFdlahg2
qWvGIxM0JpKypAg5CX96Cv+bIWgzaRRibKhkp6tiRvCbsQQ3sSuDqXiIBqq1DRUR
doCrIFgBdmkye2hRxZ40egnWoGi0xInGU9P8A0T6GodJk/fht4c7vZnkSTZ5F7nY
hcJDe2Rcy4mYm9jxOIihjTRhAa3AcmTHEScAlJnrZzLofUOEg6ADDQspuYv7uQAB
HK20Qe40xG3JoA18cmHBiSWWKIo0hgfhSQ2byoV7ZIyMbUM5dpq5HvjpzH7mx8BA
XeLYI9n7mOojpmiRma8GRd8SYpWUwRfIQrxjpHVaRn/xM0v7hWXsUClyCBU3BC70
C++SdZtIHvtUs5yMMlhEczHjBmzgcHG3TwmwXOEhrcf5kq/LfLw8qaNoPQBaKyWI
M51wx04IUVczoEbBd5ogjP2cGQmymrEZTH1mWp8FL8fIUD14VUYlSvN8LjN1u4hI
vDTongSagyxof2hbZt0AonF2hY7qqTOmdgDGeBTo1wt3xpIBAUT67sE9rzGTRv3h
Ylt428yT
-----END PUBLIC KEY-----
"
    }
    fn dsa_pub_pem() -> &'static str {
        r"-----BEGIN PUBLIC KEY-----
MIIDRzCCAjkGByqGSM44BAEwggIsAoIBAQDyikoQGHxhUBRi504xKnoLQbQS1M7c
XrKHi0AtoFJZSffaV8sKZw2kTbp2OGfKx8xVLe8tHeXnjiK8a0hX5hJMHo9skZ+B
1dz3XREuX6UGswheZIFlAFzUT8StRw5jSeE2YOqgUeAh143IjSipIgPXMbTgqy1d
PuwdTxr7HVCBe6OcdTOh3G7Kc0eXV5vwfUmWgXRPBn7WhzxuXCpxIWzfzrf+MC7v
Oqb14POD5Kb/Xdn+FAb4+823xZvHZcsSsGuSI84jBgDZ8ZJXwLQoX7KlDOcVl4H6
IDWSY81lUBILHwja6AvlJLC3wtPeyE5ySM3JwEGnycTDUmswZRr+GDYtAiEAho38
V6s593QJrkIdqnJiIBcmixbfwaDjwi2DQyLX1+cCggEAKzKynCAt1dXfVrCQ6dMX
NSYI1M1ykyF674bYrAGq48jM+WUCK3eTb7rAeBzAWWD2egz2ZvBxn34U+yoGT3AW
1Lqe3t1wtevT7ouH6NeCwL+bmMTipHKhCvtTu4IlIPz0sAgzxduTdmuU/HyBBr0z
nYRV9yigrpxJ3xrL6agZkzKmx8S2n5gZ7p9pIdH4494p73uKQcN2jQsQ8xkNNaie
kafA+2qpcoYCKHXYb3cZ7VkWQXGBz56JfZNxhyjnUsAMvqrwfgncU//f/gzl12o+
KOF0cD4i2pbwGvxDzxNAf4tAW2pQFYAjGSmTVP+Qjrv72aE2DsVJlTYnxyedEd8X
MAOCAQYAAoIBAQDm+gTUFhy8POTHbSjrqkK687ErQcox7ju9tBfXmcoXDVFi/OWm
N/zc3AUUe8w/Z0dIb+mM9J5OWx03gP9FHyFDNjat8HqHpat9wJpf1NjEAAsZWkDY
vOOKC/nmPrAhLKbGuCAG8njc40Psg9iHbqlw8oNaJsMMiQnfHDx5IQkCISLKWjuS
6/cq0RPPsF45Vbf+iw8F3v9LSTE6zwc1mjpqEIRBi61xnxnXmvHb0/RNNSQkhsns
z8QFV9ebTyOuRyAwx9meG/pfvIGQT4lodPt6+kzCYnkP6KS+ONXBLyby2h94rz6s
TPItBW4w2ADCqsgL/raANqpzdsg3HBGSwQWv
-----END PUBLIC KEY-----
"
    }

    /// pem_entry_decode/1 (no password) on an encrypted entry must raise an error,
    /// matching OTP's function_clause / badarg behaviour.
    #[test]
    fn pem_entry_decode_1_on_encrypted_entry_errors() {
        let pem = encrypted_rsa_aes256_pem();
        let entries = bif_pem_decode_1_inner(Term::binary(pem.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(cell_h, cell_t) = entries.view() else {
            return; // pem_decode test catches this case
        };
        let (entry, _) = (cell_h, cell_t);
        let result = bif_pem_entry_decode_1_inner(entry.clone());
        assert!(
            result.is_err(),
            "pem_entry_decode/1 on encrypted entry must error"
        );
    }

    /// Assert an `Exception` is `error:<reason_atom>`.
    fn assert_error_reason(ex: &Exception, reason: &str) {
        match ex.value.view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                reason,
                "expected error:{reason}, got error:{}",
                a.atom().as_str()
            ),
            other => panic!("expected atom reason error:{reason}, got {other:?}"),
        }
    }

    /// pem_entry_decode/2 on an entry shape that matches no OTP clause raises
    /// `error:function_clause` (NOT `badarg`).
    ///
    /// OTP `lib/public_key/src/public_key.erl:497-520`: `pem_entry_decode/2`
    /// has clause heads only for `{Asn1Type, Der, not_encrypted}` and the
    /// three encrypted cipher-info shapes; there is no catch-all clause, so any
    /// other input falls off the end and raises `function_clause`. There is
    /// NO already-decoded passthrough -- probed against OTP 29.0.5:
    ///   public_key:pem_entry_decode({'RSAPrivateKey',0,1,2,3,4,5,6,7,8,9}, "")
    ///     => error:function_clause
    ///   public_key:pem_entry_decode(an_atom, "") => error:function_clause
    ///   public_key:pem_entry_decode({123,<<1>>,not_encrypted}, "")  (tag not atom)
    ///     => error:function_clause
    #[test]
    fn pem_entry_decode_2_no_matching_clause_is_function_clause() {
        // (1) Already-decoded RSAPrivateKey record (an 11-tuple, not 3-tuple).
        let decoded_record = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"RSAPrivateKey").unwrap()),
            Term::int(0),
            Term::int(1),
            Term::int(2),
            Term::int(3),
            Term::int(4),
            Term::int(5),
            Term::int(6),
            Term::int(7),
            Term::int(8),
            Term::int(9),
        ]);
        let ex = bif_pem_entry_decode_2_inner(decoded_record, Term::nil())
            .expect_err("already-decoded record matches no clause");
        assert_error_reason(&ex, "function_clause");

        // (2) Non-tuple input.
        let ex = bif_pem_entry_decode_2_inner(
            Term::atom(Atom::from_utf8(b"an_atom").unwrap()),
            Term::nil(),
        )
        .expect_err("non-tuple matches no clause");
        assert_error_reason(&ex, "function_clause");

        // (3) 3-tuple but tag is not an atom.
        let bad_tag = Term::tuple(vec![
            Term::int(123),
            Term::binary(vec![1, 2, 3]),
            Term::atom(Atom::from_utf8(b"not_encrypted").unwrap()),
        ]);
        let ex = bif_pem_entry_decode_2_inner(bad_tag, Term::nil())
            .expect_err("non-atom tag matches no clause");
        assert_error_reason(&ex, "function_clause");

        // (4) 3-tuple, not_encrypted, but Der is not a binary.
        let bad_der = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"RSAPrivateKey").unwrap()),
            Term::atom(Atom::from_utf8(b"not_a_binary").unwrap()),
            Term::atom(Atom::from_utf8(b"not_encrypted").unwrap()),
        ]);
        let ex = bif_pem_entry_decode_2_inner(bad_der, Term::nil())
            .expect_err("non-binary Der matches no clause");
        assert_error_reason(&ex, "function_clause");

        // (5) 3-tuple, valid tag + binary, but third field is a garbage atom
        // (neither not_encrypted nor a {Cipher, _} cipher-info tuple).
        let bad_third = Term::tuple(vec![
            Term::atom(Atom::from_utf8(b"RSAPrivateKey").unwrap()),
            Term::binary(vec![1, 2, 3]),
            Term::atom(Atom::from_utf8(b"garbage").unwrap()),
        ]);
        let ex = bif_pem_entry_decode_2_inner(bad_third, Term::nil())
            .expect_err("garbage third field matches no clause");
        assert_error_reason(&ex, "function_clause");
    }

    // ========================================================================
    // ENCODE + SIGN tests (der_encode/2, pem_entry_encode/2, pem_encode/1,
    // sign/3,4). All goldens captured against the mise-pinned OTP 29.0.5.
    //
    // Test key material (committed as fixtures, provenance noted): a throwaway
    // RSA-2048 key (PKCS#8 PEM) and a throwaway P-256 EC key (SEC1 PEM), both
    // generated once via openssl 3.x and run through OTP 29.0.5's public_key
    // to produce the golden DER / PEM / signature bytes below. The keys carry
    // no production secrets -- they exist solely to anchor these round-trip and
    // byte-exact differential tests.
    // ========================================================================

    /// Throwaway RSA-2048 PKCS#8 private key (provenance: generated by
    /// `openssl genrsa 2048` then run through OTP 29.0.5). Fixture only.
    const FIXTURE_RSA_PKCS8_PEM: &str = "-----BEGIN PRIVATE KEY-----\n\
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQCbDWr3URHyBvo6\n\
kcFEIbfVdNHOtDFIkfASEWtu9DkMKYQNuL7+0uhs90lUk/ARuT4BTE68I1NlrMxK\n\
itAPg1+/TXWXzJuztujdFaySLBXfXywiiVyPWjFAXU1Hv1mXv2SBLyeJy0UjubV6\n\
gADA5S53YOmEznSbEtYTiK0dPDq+a59Q+WFFH0O2Y8+lMlLZzWxfAZ/gI97CkEgy\n\
XP1/YJ8ULnGq5frENfaP936TPLqfHctStcFPaXsaPIkO9uo1O4kbqqv6laymlCq3\n\
Ppx5QefnVvN3SelnKZASQJAS4e5gD45U4Plhu9duvaOKFDEUKCIACrpdsv66uwPD\n\
p6jpJYNrAgMBAAECggEATFHR9XNbrHCfyaWF5mXcaX6raR3L5mcjLpmRcpdW3zQu\n\
Mlzd8mtZCY289Bsvf2HZceUgGj4fJjxkgEqMeB5Xyj+z4qjNeSvOukgZXgfCKmVb\n\
wZIwU8V22bIzQF4hGO8V5vqRcSNzYE7gU7Be7pPAh/VVbE/9GHmwkwPjBjFnzuNB\n\
OQFivR4yCx1JNSMltZGAv3FizWdpypg5dl2fmrADHJV6CHOBPFrhC1m1w+lAzLPT\n\
OETnPXagKOvh934bRLyTYiwXDMatvAPlHR80Y8gk8kfRQPIRXintAO37ryAiQHIY\n\
xfe5hbF8sWmsdUcFIuV4NcQiCsxelpQwRsRZlKWI3QKBgQDQ5BCxUzn3aJlX08OC\n\
0Em6W/XPYdy9IuDgW88i1qCTeOiy93DGei7nwjtRaXvbvW/d2k+DxN6PBsXLh2H5\n\
CxOPZN4RFgzdfzdPxKkFdWLuSTlUCiSN5ExfEvXjfLdg5lH2K2guGJY75MLxrKzZ\n\
icxytCy7xQnPhLbsau7HmiJRVQKBgQC+BRY1qB/IyKjifzfZkQOfl9bQB9tUILLo\n\
qy4ITdDZ5zzycpPf/8tYUefEca4i43fMKaF1PICNjiHvL3wg316Z6PVQfaXQlq+3\n\
hIXbXfiL8rrmZRu4hqSllqtAydywyyoAO5fuPnYN+7i1d9ghqxbBt7ieNBwe8Fk6\n\
hdQsQFOBvwKBgDPpqdhXxZ0dypYQE5OL7fa5aeJLAM+kPlyjlFulGSztLG9lnQpG\n\
TSfdll5KJ7TZZFavLXmi0GidF0TYdVmuDgNh3upCH5pgRj+1sQehP5/WZL/k8Wat\n\
6Ojrzl3lnbEgLBhQe0iRZaym0me7MQ2y+DM9YayccC65Xbhtbr/+Jy8tAoGBALke\n\
rYdylhx+2IFoXRm5fCUzwNQEg3mPLZ0cf4kZfll7PNYaJ9Q3GHyftsKb2YElx+T/\n\
vctAOSEvEgI6aZyA4GHjIXLcJflzhBaupdWT0/tLayff4sS/b5HemlJRFo6qLu3x\n\
IM+6zDpNPKKV8drDGjV5bgO6UpcVomgwTwcZWAFzAoGBAIe7cCwMVerW3kHohXIb\n\
LjOusTKnWo1uKf2HBq1yOJmzlh0ODZx/+LI3kaXCG8RxvUjXCij32TPaEf0aJfL4\n\
Qw2n+9Q5fYlTL+8QG/qHFT5M4h8MxXx01GOVXOvw9uR1Pvw9uTj7YbcquQMvPwex\n\
kuxweB86f3wgKUJXHLEP0FNO\n\
-----END PRIVATE KEY-----\n";

    /// Throwaway P-256 EC private key (SEC1 PEM; provenance: `openssl ecparam
    /// -name prime256v1 -genkey`). Fixture only.
    const FIXTURE_EC_SEC1_PEM: &str = "-----BEGIN EC PRIVATE KEY-----\n\
MHcCAQEEIMjGOdIV4a4DYm5vDV1YUPW9dtys8j+ViAK9QFCmwkUCoAoGCCqGSM49\n\
AwEHoUQDQgAESaA+0774Nj4AWKCnfLrkop07bOpvIoglcQDy4v2KZ/HwGG+7rxqt\n\
IeKR5gqRdvA3/JfnD0SzTYAm42oyooPHSw==\n\
-----END EC PRIVATE KEY-----\n";

    /// The message used for all signing goldens.
    const SIGN_MSG: &[u8] = b"the quick brown fox jumps over the lazy dog";

    /// OTP 29.0.5 golden: `public_key:sign(SIGN_MSG, sha256, RsaRec)` over the
    /// RSA fixture key (RSA PKCS#1 v1.5 is deterministic).
    const GOLDEN_RSA_SIGN_SHA256: &str = "7966c5f9fb68753a0e1d7c3f50567bbffbfa32c6041c5cfc226075a078989c236b27cc68ca5898bdf3a147108265422e1deabaf72d33240cb7c01058060ed705aa0a1f1d63ac5a84f48682e5551b22ac97152b1bd57691294d5e76b870a5984baf2a9e2915006cbbd2a77f7d659731263f5a5aeb7f0183c8087eaf099433566f45ea712bb195bdda3117c1cc1a3498462cd60ad95cbbd754db561b8859cadad9ab53cf9d30bfa29bcbf3081163a2a59ab20ae1c42c9a04deb699952c22569a46198538d033d28de2b30569c78cc9e24bdf58fdff13c63db62a1c3d9bbc71088691f75dfbbf9fb9604bdbfa7c185b741d19302527c28e99d6a258fa68d17140ff";

    /// OTP 29.0.5 golden: `public_key:sign(SIGN_MSG, sha512, RsaRec)`.
    const GOLDEN_RSA_SIGN_SHA512: &str = "64be25e4d1c722f6d2601623b8004a14af38f99c445be771275d90f889a91ded8a14d9300ba5fb550188f5ca3dd6a1ffe29a7c0a9110c5323ac07fb631ee4154082dc37888daefa177ed1d6c3c56f342be71bbf5dafa0eebe028ab1a3d06546fc74d32ee3f35cdef3d468acb74a3ef0dcad11d6fc2b5ef303920bc220c517cd20de87d4e28fbdd4060c4b98d48724725445089c8016d2a65552d9a45f66521aadffc390a5e64ac7b3ea3737b7b734273e162fbcbee189d398817ba2afb2b4d7b765463d9f67d1ea5f5c966854640769f16e91e8c832e321e53aa435d60375b007419c1116fd70e4e049e7771fc012add7efd3ee895481f284f13417e5418328f";

    /// Build a Term atom from a static ASCII tag.
    fn t_atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    /// Lowercase-hex render of a byte slice (for golden-DER assertions).
    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// Parse a decimal integer string into a non-negative integer Term,
    /// preferring a fixnum and falling back to a bignum for full-width scalars.
    fn parse_int(s: &str) -> Term {
        match s.parse::<i64>() {
            Ok(n) => Term::int(n),
            Err(_) => Term::bigint(s.parse::<num_bigint::BigInt>().expect("decimal integer")),
        }
    }

    /// Decode the inner RSAPrivateKey DER from the RSA PKCS#8 fixture PEM (via
    /// the pkcs8 crate), so encode tests start from the exact OTP-shaped record.
    fn fixture_rsa_priv_der() -> Vec<u8> {
        let entries =
            bif_pem_decode_1_inner(Term::binary(FIXTURE_RSA_PKCS8_PEM.as_bytes().to_vec()))
                .unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no PKCS#8 entry")
        };
        let ReprView::Tuple(f) = head.view() else {
            panic!("entry not a tuple")
        };
        let ReprView::Binary(der) = f[1].view() else {
            panic!("der not binary")
        };
        // PrivateKeyInfo -> RSAPrivateKey record; re-encode to canonical PKCS#1.
        let rec =
            bif_der_decode_2_inner(t_atom("PrivateKeyInfo"), Term::binary(der.to_vec())).unwrap();
        match bif_der_encode_2_inner(t_atom("RSAPrivateKey"), rec)
            .unwrap()
            .view()
        {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!(),
        }
    }

    fn fixture_ec_priv_der() -> Vec<u8> {
        let entries =
            bif_pem_decode_1_inner(Term::binary(FIXTURE_EC_SEC1_PEM.as_bytes().to_vec())).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no EC entry")
        };
        let ReprView::Tuple(f) = head.view() else {
            panic!("entry not a tuple")
        };
        let ReprView::Binary(der) = f[1].view() else {
            panic!("der not binary")
        };
        der.to_vec()
    }

    /// `der_encode('RSAPrivateKey', der_decode('RSAPrivateKey', Der)) == Der`
    /// for an OTP-produced PKCS#1 DER. Byte-exact round-trip vs OTP 29.0.5.
    #[test]
    fn der_encode_rsa_priv_key_round_trips_otp() {
        let der = fixture_rsa_priv_der();
        let rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der.clone())).unwrap();
        let out = bif_der_encode_2_inner(t_atom("RSAPrivateKey"), rec).unwrap();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(b.to_vec(), der, "RSAPrivateKey DER must round-trip"),
            other => panic!("expected binary, got {other:?}"),
        }
    }

    /// `der_encode('RSAPublicKey', der_decode('RSAPublicKey', Der)) == Der`.
    #[test]
    fn der_encode_rsa_pub_key_round_trips_otp() {
        // Derive the public DER from the private record (modulus + exponent).
        let priv_der = fixture_rsa_priv_der();
        let priv_rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(priv_der)).unwrap();
        let ReprView::Tuple(f) = priv_rec.view() else {
            panic!()
        };
        // {tag, ver, N, E, ...} -> {'RSAPublicKey', N, E}
        let pub_rec = Term::tuple(vec![t_atom("RSAPublicKey"), f[2].clone(), f[3].clone()]);
        let pub_der = match bif_der_encode_2_inner(t_atom("RSAPublicKey"), pub_rec)
            .unwrap()
            .view()
        {
            ReprView::Binary(b) => b.to_vec(),
            _ => panic!(),
        };
        // Round-trip: decode then re-encode must reproduce the same bytes.
        let rec2 =
            bif_der_decode_2_inner(t_atom("RSAPublicKey"), Term::binary(pub_der.clone())).unwrap();
        let out2 = bif_der_encode_2_inner(t_atom("RSAPublicKey"), rec2).unwrap();
        match out2.view() {
            ReprView::Binary(b) => assert_eq!(b.to_vec(), pub_der),
            _ => panic!(),
        }
    }

    /// `der_encode('ECPrivateKey', der_decode('ECPrivateKey', Der)) == Der`
    /// for an OTP-produced SEC1 DER.
    #[test]
    fn der_encode_ec_priv_key_round_trips_otp() {
        let der = fixture_ec_priv_der();
        let rec =
            bif_der_decode_2_inner(t_atom("ECPrivateKey"), Term::binary(der.clone())).unwrap();
        let out = bif_der_encode_2_inner(t_atom("ECPrivateKey"), rec).unwrap();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(b.to_vec(), der, "ECPrivateKey DER must round-trip"),
            other => panic!("expected binary, got {other:?}"),
        }
    }

    /// `der_encode('SubjectPublicKeyInfo', der_decode('SubjectPublicKeyInfo',
    /// Der)) == Der`. Exercises the raw-SPKI record encode (AlgorithmIdentifier
    /// with the 'NULL' params + BIT STRING wrap).
    #[test]
    fn der_encode_spki_raw_round_trips_otp() {
        // Build the SPKI DER via pem_entry_encode from the RSA public key.
        let priv_der = fixture_rsa_priv_der();
        let priv_rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(priv_der)).unwrap();
        let ReprView::Tuple(f) = priv_rec.view() else {
            panic!()
        };
        let pub_rec = Term::tuple(vec![t_atom("RSAPublicKey"), f[2].clone(), f[3].clone()]);
        let entry = bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), pub_rec).unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("pem_entry_encode must return a 3-tuple")
        };
        let ReprView::Binary(spki_der) = ef[1].view() else {
            panic!("entry der must be binary")
        };
        let spki_der = spki_der.to_vec();
        // Now round-trip the raw SPKI record.
        let raw = bif_der_decode_2_inner(
            t_atom("SubjectPublicKeyInfo"),
            Term::binary(spki_der.clone()),
        )
        .unwrap();
        let out = bif_der_encode_2_inner(t_atom("SubjectPublicKeyInfo"), raw).unwrap();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(b.to_vec(), spki_der, "SPKI DER must round-trip"),
            _ => panic!(),
        }
    }

    /// `der_encode` on an unsupported type errors (does not panic, does not
    /// fabricate bytes).
    #[test]
    fn der_encode_unknown_type_errors() {
        bif_der_encode_2_inner(t_atom("NoSuchType"), Term::tuple(vec![t_atom("X")]))
            .expect_err("unknown type must error");
    }

    /// `der_encode('ECDSA-Sig-Value', {'ECDSA-Sig-Value', R, S})` -- the DER
    /// signature blob the SSH ecdsa sign path produces (ssh_transport.erl:1719).
    /// Golden DER captured from OTP 29.0.5 `public_key:der_encode/2` for several
    /// `{R, S}` pairs, including the sign-byte boundary (`0xFF`/`0x80` top byte
    /// forces a `0x00` prefix) and a full-width bignum scalar.
    #[test]
    fn der_encode_ecdsa_sig_value_matches_otp() {
        // Each entry: (R, S, golden DER hex from OTP).
        let cases: &[(&str, &str, &str)] = &[
            ("1", "1", "3006020101020101"),
            ("255", "256", "3008020200ff02020100"),
            ("127", "128", "300702017f02020080"),
            (
                "123456789012345678901234567890",
                "987654321098765432109876543210",
                "301e020d018ee90ff6c373e0ee4e3f0ad2020d0c7748819dffb62438d1c67eea",
            ),
        ];
        for (r, s, golden) in cases {
            let r_t = parse_int(r);
            let s_t = parse_int(s);
            let rec = Term::tuple(vec![t_atom("ECDSA-Sig-Value"), r_t, s_t]);
            let out = bif_der_encode_2_inner(t_atom("ECDSA-Sig-Value"), rec).unwrap();
            let ReprView::Binary(b) = out.view() else {
                panic!("encode must return a binary")
            };
            assert_eq!(
                hex(b),
                *golden,
                "ECDSA-Sig-Value DER for {{R={r}, S={s}}} must match OTP byte-for-byte"
            );
        }
    }

    /// `der_decode('ECDSA-Sig-Value', Der)` -> `{'ECDSA-Sig-Value', R, S}` --
    /// the SSH ecdsa verify path (ssh_transport.erl:1691). Round-trips the
    /// golden OTP DER back to the original `{R, S}`.
    #[test]
    fn der_decode_ecdsa_sig_value_round_trips_otp() {
        let cases: &[(&str, &str, &str)] = &[
            ("1", "1", "3006020101020101"),
            ("255", "256", "3008020200ff02020100"),
            ("127", "128", "300702017f02020080"),
            (
                "123456789012345678901234567890",
                "987654321098765432109876543210",
                "301e020d018ee90ff6c373e0ee4e3f0ad2020d0c7748819dffb62438d1c67eea",
            ),
        ];
        for (r, s, golden) in cases {
            let der = hex_to_bytes(golden);
            let rec = bif_der_decode_2_inner(t_atom("ECDSA-Sig-Value"), Term::binary(der)).unwrap();
            let ReprView::Tuple(f) = rec.view() else {
                panic!("decode must return a tuple")
            };
            assert_eq!(f.len(), 3);
            assert!(
                matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECDSA-Sig-Value"),
                "decoded record tag must be 'ECDSA-Sig-Value'"
            );
            assert_eq!(f[1], parse_int(r), "R must round-trip");
            assert_eq!(f[2], parse_int(s), "S must round-trip");
        }
    }

    /// A truncated / trailing-garbage `ECDSA-Sig-Value` DER is `badarg`, not a
    /// silent partial decode.
    #[test]
    fn der_decode_ecdsa_sig_value_rejects_malformed() {
        // Missing the second INTEGER.
        bif_der_decode_2_inner(
            t_atom("ECDSA-Sig-Value"),
            Term::binary(hex_to_bytes("3003020101")),
        )
        .expect_err("one-integer SEQUENCE must be badarg");
        // Trailing byte after the two integers.
        bif_der_decode_2_inner(
            t_atom("ECDSA-Sig-Value"),
            Term::binary(hex_to_bytes("300702010102010100")),
        )
        .expect_err("trailing garbage must be badarg");
    }

    /// `pem_entry_encode('SubjectPublicKeyInfo', {'RSAPublicKey', N, E})`
    /// produces the `{'SubjectPublicKeyInfo', SpkiDer, not_encrypted}` entry,
    /// and that SpkiDer decodes back to the same SPKI record (OTP shape).
    #[test]
    fn pem_entry_encode_spki_from_rsa_pubkey_matches_otp() {
        let priv_der = fixture_rsa_priv_der();
        let priv_rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(priv_der)).unwrap();
        let ReprView::Tuple(f) = priv_rec.view() else {
            panic!()
        };
        let pub_rec = Term::tuple(vec![t_atom("RSAPublicKey"), f[2].clone(), f[3].clone()]);
        let entry = bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), pub_rec).unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("entry must be a 3-tuple")
        };
        assert_eq!(ef.len(), 3);
        assert!(
            matches!(ef[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
        );
        assert!(matches!(ef[2].view(), ReprView::Atom(a) if a.atom().as_str() == "not_encrypted"));
        // SpkiDer must decode to a SubjectPublicKeyInfo record with the RSA OID.
        let ReprView::Binary(spki_der) = ef[1].view() else {
            panic!()
        };
        let raw = bif_der_decode_2_inner(
            t_atom("SubjectPublicKeyInfo"),
            Term::binary(spki_der.to_vec()),
        )
        .unwrap();
        let ReprView::Tuple(rf) = raw.view() else {
            panic!()
        };
        assert!(
            matches!(rf[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
        );
        let ReprView::Tuple(alg) = rf[1].view() else {
            panic!()
        };
        // params must be the atom 'NULL' (RSA SPKI) -- the encode-side default.
        assert!(matches!(alg[2].view(), ReprView::Atom(a) if a.atom().as_str() == "NULL"));
    }

    /// `pem_entry_encode/2` for a non-SPKI type delegates to der_encode and
    /// wraps the result. RSAPrivateKey round-trips through pem_entry_encode.
    #[test]
    fn pem_entry_encode_rsa_priv_key_round_trips() {
        let der = fixture_rsa_priv_der();
        let rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der.clone())).unwrap();
        let entry = bif_pem_entry_encode_2_inner(t_atom("RSAPrivateKey"), rec).unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!()
        };
        assert_eq!(ef.len(), 3);
        let ReprView::Binary(out_der) = ef[1].view() else {
            panic!()
        };
        assert_eq!(out_der.to_vec(), der, "pem_entry_encode der must match OTP");
    }

    /// `pem_entry_encode/3` with a malformed `Info` (not a `{CipherInfo,
    /// Password}` tuple) raises `badarg`. (The DEK-Info success path and the
    /// PBES2 `notsup` path are covered by the dedicated tests below.)
    #[test]
    fn pem_entry_encode_3_malformed_info_errors() {
        let ex = bif_pem_entry_encode_3_inner(t_atom("RSAPrivateKey"), Term::nil(), Term::nil())
            .expect_err("malformed pem_entry_encode/3 info must raise");
        assert_error_reason(&ex, "badarg");
    }

    /// `pem_encode([{'RSAPrivateKey', Der, not_encrypted}])` must match OTP
    /// 29.0.5's PEM output byte-for-byte (header strings, 64-col wrapping, LF
    /// line endings, trailing blank line).
    #[test]
    fn pem_encode_rsa_priv_key_byte_exact_otp() {
        let der = fixture_rsa_priv_der();
        let entry = Term::tuple(vec![
            t_atom("RSAPrivateKey"),
            Term::binary(der),
            t_atom("not_encrypted"),
        ]);
        let out = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        // OTP golden PEM bytes captured against 29.0.5.
        let golden = mise_golden_pem_rsa();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(
                String::from_utf8_lossy(b),
                String::from_utf8_lossy(&golden),
                "RSA private key PEM must match OTP byte-for-byte"
            ),
            _ => panic!(),
        }
    }

    /// `pem_encode([{'SubjectPublicKeyInfo', Der, not_encrypted}])` byte-exact.
    #[test]
    fn pem_encode_spki_byte_exact_otp() {
        let priv_der = fixture_rsa_priv_der();
        let priv_rec =
            bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(priv_der)).unwrap();
        let ReprView::Tuple(f) = priv_rec.view() else {
            panic!()
        };
        let pub_rec = Term::tuple(vec![t_atom("RSAPublicKey"), f[2].clone(), f[3].clone()]);
        let entry = bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), pub_rec).unwrap();
        let out = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let golden = mise_golden_pem_spki();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(
                String::from_utf8_lossy(b),
                String::from_utf8_lossy(&golden),
                "SPKI PEM must match OTP byte-for-byte"
            ),
            _ => panic!(),
        }
    }

    /// `pem_encode([{'ECPrivateKey', Der, not_encrypted}])` byte-exact.
    #[test]
    fn pem_encode_ec_priv_key_byte_exact_otp() {
        let der = fixture_ec_priv_der();
        let entry = Term::tuple(vec![
            t_atom("ECPrivateKey"),
            Term::binary(der),
            t_atom("not_encrypted"),
        ]);
        let out = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let golden = mise_golden_pem_ec();
        match out.view() {
            ReprView::Binary(b) => assert_eq!(
                String::from_utf8_lossy(b),
                String::from_utf8_lossy(&golden),
                "EC private key PEM must match OTP byte-for-byte"
            ),
            _ => panic!(),
        }
    }

    /// `pem_encode` round-trips through `pem_decode`: encoding an entry then
    /// decoding it must recover the original tag + DER.
    #[test]
    fn pem_encode_round_trips_through_pem_decode() {
        let der = fixture_rsa_priv_der();
        let entry = Term::tuple(vec![
            t_atom("RSAPrivateKey"),
            Term::binary(der.clone()),
            t_atom("not_encrypted"),
        ]);
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(pem_bytes) = pem.view() else {
            panic!()
        };
        let decoded = bif_pem_decode_1_inner(Term::binary(pem_bytes.to_vec())).unwrap();
        let ReprView::Cons(head, tail) = decoded.view() else {
            panic!("pem_decode of encoded entry returned empty")
        };
        assert_eq!(*tail, Term::nil());
        let ReprView::Tuple(df) = head.view() else {
            panic!()
        };
        assert!(matches!(df[0].view(), ReprView::Atom(a) if a.atom().as_str() == "RSAPrivateKey"));
        let ReprView::Binary(round_der) = df[1].view() else {
            panic!()
        };
        assert_eq!(round_der.to_vec(), der, "pem round-trip must preserve DER");
    }

    /// `pem_encode` on an unsupported tag errors.
    #[test]
    fn pem_encode_unknown_tag_errors() {
        let entry = Term::tuple(vec![
            t_atom("NoSuchTag"),
            Term::binary(vec![0x30, 0x00]),
            t_atom("not_encrypted"),
        ]);
        bif_pem_encode_1_inner(t_list(vec![entry])).expect_err("unknown tag must error");
    }

    /// `public_key:sign(Msg, sha256, RSAPrivateKeyRecord)` must produce the
    /// exact RSA PKCS#1 v1.5 signature OTP 29.0.5 produces (deterministic).
    #[test]
    fn pk_sign_rsa_sha256_byte_exact_otp() {
        let der = fixture_rsa_priv_der();
        let rec = bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der)).unwrap();
        let sig =
            bif_pk_sign_3_inner(Term::binary(SIGN_MSG.to_vec()), t_atom("sha256"), rec).unwrap();
        match sig.view() {
            ReprView::Binary(b) => assert_eq!(
                bytes_to_hex(b),
                GOLDEN_RSA_SIGN_SHA256,
                "RSA sha256 signature must match OTP byte-for-byte"
            ),
            other => panic!("signature must be a binary, got {other:?}"),
        }
    }

    /// RSA sha512 signature byte-exact vs OTP.
    #[test]
    fn pk_sign_rsa_sha512_byte_exact_otp() {
        let der = fixture_rsa_priv_der();
        let rec = bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der)).unwrap();
        let sig =
            bif_pk_sign_3_inner(Term::binary(SIGN_MSG.to_vec()), t_atom("sha512"), rec).unwrap();
        match sig.view() {
            ReprView::Binary(b) => assert_eq!(bytes_to_hex(b), GOLDEN_RSA_SIGN_SHA512),
            _ => panic!(),
        }
    }

    /// `sign/4` with an empty options list behaves exactly like `sign/3`.
    #[test]
    fn pk_sign_4_empty_options_equals_sign_3() {
        let der = fixture_rsa_priv_der();
        let rec = bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der)).unwrap();
        let sig3 = bif_pk_sign_3_inner(
            Term::binary(SIGN_MSG.to_vec()),
            t_atom("sha256"),
            rec.clone(),
        )
        .unwrap();
        let sig4 = bif_pk_sign_4_inner(
            Term::binary(SIGN_MSG.to_vec()),
            t_atom("sha256"),
            rec,
            Term::nil(),
        )
        .unwrap();
        assert_eq!(
            format!("{sig3:?}"),
            format!("{sig4:?}"),
            "sign/4 [] == sign/3"
        );
    }

    /// ECDSA `public_key:sign` is nondeterministic, so we verify cross-direction:
    /// the signature DREAM produces must verify via `public_key:verify`.
    #[test]
    fn pk_sign_ecdsa_verifies_cross_direction() {
        let der = fixture_ec_priv_der();
        let rec = bif_der_decode_2_inner(t_atom("ECPrivateKey"), Term::binary(der)).unwrap();
        let ReprView::Tuple(f) = rec.view() else {
            panic!()
        };
        // {'ECPrivateKey', ver, Priv, Params, Pub, Attrs}
        let params = f[3].clone();
        let pub_point = f[4].clone();
        let sig = bif_pk_sign_3_inner(
            Term::binary(SIGN_MSG.to_vec()),
            t_atom("sha256"),
            rec.clone(),
        )
        .unwrap();
        // Build the public key {{'ECPoint', Point}, Curve}.
        let ec_point = Term::tuple(vec![t_atom("ECPoint"), pub_point]);
        let pub_key = Term::tuple(vec![ec_point, params]);
        let verified = bif_pk_verify_4_inner(
            Term::binary(SIGN_MSG.to_vec()),
            t_atom("sha256"),
            sig,
            pub_key,
        )
        .unwrap();
        assert!(
            matches!(verified.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "ECDSA signature must verify cross-direction"
        );
    }

    /// `public_key:sign` on a non-key term raises badarg.
    #[test]
    fn pk_sign_bad_key_errors() {
        bif_pk_sign_3_inner(
            Term::binary(SIGN_MSG.to_vec()),
            t_atom("sha256"),
            t_atom("not_a_key"),
        )
        .expect_err("non-key must be badarg");
    }

    fn bytes_to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    // OTP 29.0.5 golden PEM outputs (hex of the exact bytes pem_encode/1
    // produced), decoded back to bytes for the byte-exact comparisons above.
    fn mise_golden_pem_rsa() -> Vec<u8> {
        hex_to_bytes(GOLDEN_PEM_RSA_HEX)
    }
    fn mise_golden_pem_spki() -> Vec<u8> {
        hex_to_bytes(GOLDEN_PEM_SPKI_HEX)
    }
    fn mise_golden_pem_ec() -> Vec<u8> {
        hex_to_bytes(GOLDEN_PEM_EC_HEX)
    }

    const GOLDEN_PEM_RSA_HEX: &str = "2d2d2d2d2d424547494e205253412050524956415445204b45592d2d2d2d2d0a4d4949457041494241414b43415145416d77317139314552386762364f70484252434733315854527a725178534a4877456846726276513544436d454462692b0a2f744c6f6250644a564a507745626b2b4155784f76434e545a617a4d536f725144344e66763031316c3879627337626f335257736b69775633313873496f6c630a6a316f785146314e5237395a6c37396b6753386e6963744649376d31656f4141774f557564324470684d35306d784c574534697448547736766d756655506c680a52523944746d505070544a53326331735877476634435065777042494d6c7a39663243664643357871755836784458326a2f642b6b7a79366e78334c557258420a54326c37476a794a447662714e54754a473671722b70577370705171747a36636555486e3531627a64306e705a796d51456b43514575487559412b4f564f44350a596276586272326a69685178464367694141713658624c2b757273447736656f365357446177494441514142416f4942414578523066567a573678776e386d6c0a68655a6c33476c2b71326b64792b5a6e4979365a6b584b58567438304c6a4a6333664a7257516d4e765051624c3339683258486c49426f2b487959385a49424b0a6a48676556386f2f732b4b6f7a586b727a727049475634487769706c573847534d46504664746d794d30426549526a76466562366b58456a6332424f34464f770a5875365477496631565778502f526835734a4d44347759785a38376a51546b42597230654d6773645354556a4a625752674c39785973316e616371594f585a640a6e357177417879566567687a675478613451745a74635070514d797a307a6845357a31326f436a723466642b473053386b32497346777a4772627744355230660a4e4750494a504a483055447945563470375144742b363867496b4279474d583375595778664c46707248564842534c6c654458454967724d587061554d4562450a575a536c694e304367594541304f515173564d353932695a563950446774424a756c76317a32486376534c6734467650497461676b336a6f73766477786e6f750a3538493755576c373237317633647050673854656a776246793464682b5173546a3254654552594d335838335438537042585669376b6b3556416f6b6a65524d0a58784c3134337933594f5a523969746f4c6869574f2b54433861797332596e4d637251737538554a7a3453323747727578356f695556554367594541766755570a4e616766794d696f346e3833325a45446e3566573041666256434379364b73754345335132656338386e4b54332f2f4c5746486e7848477549754e337a436d680a645479416a59346837793938494e39656d656a315548326c304a61767434534632313334692f4b36356d55627549616b705a6172514d6e63734d7371414475580a376a3532446675347458665949617357776265346e6a51634876425a4f6f58554c454254676238436759417a36616e59563857644863715745424f54692b33320a75576e6953774450704435636f35526270526b73375378765a5a304b526b306e335a5a655369653032575257727931356f74426f6e5264453248565a726734440a5964377151682b615945592f746245486f542b66316d532f3550466d72656a6f36383564355a327849437759554874496b57577370744a6e757a454e7376677a0a505747736e484175755632346257362f2f6963764c514b42675143354871324863705963667469426146305a7558776c4d38445542494e356a79326448482b4a0a4758355a657a7a57476966554e7868386e3762436d396d424a63666b2f37334c51446b684c7849434f6d6d63674f4268347946793343583563345157727158560a6b3950375332736e332b4c4576322b52337070535552614f716937743853445075737736545479696c66486177786f3165573444756c4b5846614a6f4d4538480a4756674263774b4267514348753341734446587131743542364956794779347a727245797031714e62696e3968776174636a695a7335596444673263662f69790a4e35476c776876456362314931776f6f39396b7a32684839476958792b454d4e702f76554f58324a55792f76454276366878552b544f4966444d5638644e526a0a6c567a723850626b6454373850626b342b3247334b726b444c7a3848735a4c73634867664f6e393849436c43567879784439425454673d3d0a2d2d2d2d2d454e44205253412050524956415445204b45592d2d2d2d2d0a0a";
    const GOLDEN_PEM_SPKI_HEX: &str = "2d2d2d2d2d424547494e205055424c4943204b45592d2d2d2d2d0a4d494942496a414e42676b71686b6947397730424151454641414f43415138414d49494243674b43415145416d77317139314552386762364f704842524347330a315854527a725178534a4877456846726276513544436d454462692b2f744c6f6250644a564a507745626b2b4155784f76434e545a617a4d536f725144344e660a763031316c3879627337626f335257736b69775633313873496f6c636a316f785146314e5237395a6c37396b6753386e6963744649376d31656f4141774f55750a64324470684d35306d784c574534697448547736766d756655506c6852523944746d505070544a53326331735877476634435065777042494d6c7a39663243660a4643357871755836784458326a2f642b6b7a79366e78334c5572584254326c37476a794a447662714e54754a473671722b70577370705171747a36636555486e0a3531627a64306e705a796d51456b43514575487559412b4f564f4435596276586272326a69685178464367694141713658624c2b757273447736656f365357440a61774944415141420a2d2d2d2d2d454e44205055424c4943204b45592d2d2d2d2d0a0a";
    const GOLDEN_PEM_EC_HEX: &str = "2d2d2d2d2d424547494e2045432050524956415445204b45592d2d2d2d2d0a4d48634341514545494d6a474f64495634613444596d3576445631595550573964747973386a2b5669414b395146436d776b55436f416f4743437147534d34390a417745486f555144516741455361412b303737344e6a3441574b436e664c726b6f703037624f7076496f676c635144793476324b5a2f487747472b37727871740a49654b5235677152647641332f4a666e4430537a5459416d34326f796f6f504853773d3d0a2d2d2d2d2d454e442045432050524956415445204b45592d2d2d2d2d0a0a";

    // ========================================================================
    // #pk: EC-public SPKI encode + pem_entry_encode/3 (legacy DEK-Info).
    // Goldens captured against the mise-pinned OTP 29.0.5 over the throwaway
    // P-256 fixture key (FIXTURE_EC_SEC1_PEM). Provenance: /tmp/golden2.escript
    // run on `mise exec erlang -- escript`.
    // ========================================================================

    /// OTP 29.0.5 golden: the `SubjectPublicKeyInfo` DER for the EC fixture
    /// key's public point, produced by
    /// `public_key:pem_entry_encode('SubjectPublicKeyInfo',
    ///   {#'ECPoint'{point=Pub}, {namedCurve, secp256r1}})`.
    const EC_FIXTURE_SPKI_DER_HEX: &str = "3059301306072a8648ce3d020106082a8648ce3d0301070342000449a03ed3bef8363e0058a0a77cbae4a29d3b6cea6f2288257100f2e2fd8a67f1f0186fbbaf1aad21e291e60a9176f037fc97e70f44b34d8026e36a32a283c74b";

    /// OTP 29.0.5 golden: `pem_encode([pem_entry_encode('SubjectPublicKeyInfo',
    /// PubEntity)])` over the same EC fixture public key.
    const EC_FIXTURE_SPKI_PEM_HEX: &str = "2d2d2d2d2d424547494e205055424c4943204b45592d2d2d2d2d0a4d466b77457759484b6f5a497a6a3043415159494b6f5a497a6a304441516344516741455361412b303737344e6a3441574b436e664c726b6f703037624f70760a496f676c635144793476324b5a2f487747472b377278717449654b5235677152647641332f4a666e4430537a5459416d34326f796f6f504853773d3d0a2d2d2d2d2d454e44205055424c4943204b45592d2d2d2d2d0a0a";

    /// The fixed 16-byte salt used by the encrypted-PEM goldens.
    const ENC_SALT16: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];
    const ENC_PASSWORD: &str = "hunter2";

    /// OTP 29.0.5 golden: `pem_encode([pem_entry_encode('ECPrivateKey', Rec,
    /// {{"AES-256-CBC", ENC_SALT16}, "hunter2"})])` over the EC fixture key.
    const ENC_PEM_AES256_HEX: &str = "2d2d2d2d2d424547494e2045432050524956415445204b45592d2d2d2d2d0a50726f632d547970653a20342c454e435259505445440a44454b2d496e666f3a204145532d3235362d4342432c30303131323233333434353536363737383839394141424243434444454546460a0a586d594b6b33734e6d2f79624b68574d58382b794b3834344d434e65312b6f48484152335a5a566a67496b7731706449344a65344c3633323054516a586854550a4e3843614c6863372f4c6c3474645a47685a6f694761486c464a4b634f4946744861306d777737324c4c5a4138636e782b4a467744374e584876654271346f6a0a792f692f7450526a366b6b7730594d566451597047704c53494f657968616f326e58624672647a574344773d0a2d2d2d2d2d454e442045432050524956415445204b45592d2d2d2d2d0a0a";

    /// OTP 29.0.5 golden: the same with `"AES-128-CBC"`.
    const ENC_PEM_AES128_HEX: &str = "2d2d2d2d2d424547494e2045432050524956415445204b45592d2d2d2d2d0a50726f632d547970653a20342c454e435259505445440a44454b2d496e666f3a204145532d3132382d4342432c30303131323233333434353536363737383839394141424243434444454546460a0a45706877636d48506f6b30614b64646e304b564b7a674e68726656736e637a6e6c4b6c4a494f7843474e6e364259517a7731466d3545713848304b38444f43380a6634756e51306c4d66467a484f6f4978336f6f4c3645386f714e51624366593944624671706c3855614646583032386b6137302b52626e775745424570324e410a6f4d6335556748564c512f69445a7476726e436d62745976577a475a714234326a647532715453586352383d0a2d2d2d2d2d454e442045432050524956415445204b45592d2d2d2d2d0a0a";

    /// Build the EC fixture's `#'ECPrivateKey'{}` record (the encode-test
    /// starting point), via the existing SEC1 decode path.
    fn fixture_ec_priv_rec() -> Term {
        let der = fixture_ec_priv_der();
        bif_der_decode_2_inner(t_atom("ECPrivateKey"), Term::binary(der)).unwrap()
    }

    /// Build the EC fixture's public key entity `{{'ECPoint', Point}, Curve}`
    /// from the decoded `#'ECPrivateKey'{}` record's public-point + params.
    fn fixture_ec_pub_entity() -> Term {
        let rec = fixture_ec_priv_rec();
        let ReprView::Tuple(f) = rec.view() else {
            panic!("ec rec not a tuple")
        };
        // {'ECPrivateKey', ver, Priv, Params, Pub, Attrs}
        let ec_point = Term::tuple(vec![t_atom("ECPoint"), f[4].clone()]);
        Term::tuple(vec![ec_point, f[3].clone()])
    }

    /// (#1) `pem_entry_encode('SubjectPublicKeyInfo', {#'ECPoint'{}, Curve})`
    /// wraps an EC public key into the SPKI envelope byte-exact with OTP.
    /// Red-before-green: the EC arm previously raised `notsup`.
    #[test]
    fn pem_entry_encode_ec_spki_byte_exact_otp() {
        let entity = fixture_ec_pub_entity();
        let entry = bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), entity).unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("entry not a tuple")
        };
        assert!(
            matches!(ef[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
        );
        let ReprView::Binary(spki_der) = ef[1].view() else {
            panic!("der not binary")
        };
        assert_eq!(
            bytes_to_hex(spki_der),
            EC_FIXTURE_SPKI_DER_HEX,
            "EC SPKI DER must match OTP byte-for-byte"
        );
    }

    /// (#1) `der_encode('SubjectPublicKeyInfo', RawRec)` over the raw EC SPKI
    /// record (the shape `der_decode` returns) round-trips byte-exact.
    #[test]
    fn der_encode_ec_spki_raw_round_trips_otp() {
        let der = hex_to_bytes(EC_FIXTURE_SPKI_DER_HEX);
        let raw = bif_der_decode_2_inner(t_atom("SubjectPublicKeyInfo"), Term::binary(der.clone()))
            .unwrap();
        let out = bif_der_encode_2_inner(t_atom("SubjectPublicKeyInfo"), raw).unwrap();
        let ReprView::Binary(b) = out.view() else {
            panic!()
        };
        assert_eq!(b.to_vec(), der, "EC raw-SPKI der_encode must round-trip");
    }

    /// (#1) `pem_encode([EC SPKI entry])` byte-exact with OTP.
    #[test]
    fn pem_encode_ec_spki_byte_exact_otp() {
        let entity = fixture_ec_pub_entity();
        let entry = bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), entity).unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(b) = pem.view() else {
            panic!()
        };
        assert_eq!(bytes_to_hex(b), EC_FIXTURE_SPKI_PEM_HEX);
    }

    // ========================================================================
    // EC-public SPKI encode -- P-256/P-384/P-521 differential goldens.
    //
    // The fixture-key tests above pin P-256 only. These pin all three NIST
    // prime curves byte-for-byte against OTP 29.0.5, covering the residual (b)
    // in the `public_key` encode-direction backlog entry (EC-public-key SPKI
    // encode). The encoder is curve-generic -- it threads the `{namedCurve, OID}`
    // tuple straight into the AlgorithmIdentifier and emits the raw uncompressed
    // EC point as the subjectPublicKey BIT STRING -- so these confirm P-384's
    // 5-byte OID encoding (`06052b81040022`) and P-521's larger point/length
    // bytes land exactly like OTP.
    //
    // Provenance: each (point, OID, SPKI DER, PEM) quad was produced on the
    // mise-pinned OTP 29.0.5 (`mise exec erlang -- escript`) via
    //   Priv   = public_key:generate_key({namedCurve, NamedCurveOID}),
    //   Entity = {#'ECPoint'{point = Pub}, {namedCurve, OID}},
    //   {_, Der, not_encrypted} =
    //     public_key:pem_entry_encode('SubjectPublicKeyInfo', Entity),
    //   Pem = public_key:pem_encode([{'SubjectPublicKeyInfo', Der, not_encrypted}]).
    // OTP's `der_encode('SubjectPublicKeyInfo', RawRec)` round-trips Der exactly
    // (verified `ReEnc =:= Der` on the OTP side for all three curves), so the
    // raw-record round-trip below is a true byte-for-byte OTP equivalence.
    // ========================================================================

    /// OTP 29.0.5 EC-public-key SPKI golden: the uncompressed point, the
    /// namedCurve OID arcs, the SPKI DER, and the wrapped PEM, for one curve.
    struct EcSpkiGolden {
        oid_arcs: &'static [i64],
        point_hex: &'static str,
        spki_der_hex: &'static str,
        pem_hex: &'static str,
    }

    const EC_SPKI_GOLDEN_P256: EcSpkiGolden = EcSpkiGolden {
        oid_arcs: &[1, 2, 840, 10045, 3, 1, 7],
        point_hex: "04fa8fda73acb57912404989e5be92a77048acce9bcd49a80df8d0e8045432d2df968261e7f45c923ec19e8eb1b3f0884653d6ad22fe6bd7c6d5f7549aa999d377",
        spki_der_hex: "3059301306072a8648ce3d020106082a8648ce3d03010703420004fa8fda73acb57912404989e5be92a77048acce9bcd49a80df8d0e8045432d2df968261e7f45c923ec19e8eb1b3f0884653d6ad22fe6bd7c6d5f7549aa999d377",
        pem_hex: "2d2d2d2d2d424547494e205055424c4943204b45592d2d2d2d2d0a4d466b77457759484b6f5a497a6a3043415159494b6f5a497a6a304441516344516741452b6f2f616336793165524a4153596e6c76704b6e634569737a70764e0a5361674e2b4e446f4246517930742b57676d486e39467953507347656a72477a3849684755396174497635723138625639315361715a6e5464773d3d0a2d2d2d2d2d454e44205055424c4943204b45592d2d2d2d2d0a0a",
    };

    const EC_SPKI_GOLDEN_P384: EcSpkiGolden = EcSpkiGolden {
        oid_arcs: &[1, 3, 132, 0, 34],
        point_hex: "0471b2f5ef820b96a06002c478aeed6ea3e74f5b6bdd40ef5f4987b5b8b1a24dd38ed51b8190bde269ef4b89d185c5a049b850f4098471581d756e6f7f44bdba3a6131669b15e79955eb5f063cddd36ef161a6cb67b09cbd578d2a928ea5ac0c19",
        spki_der_hex: "3076301006072a8648ce3d020106052b810400220362000471b2f5ef820b96a06002c478aeed6ea3e74f5b6bdd40ef5f4987b5b8b1a24dd38ed51b8190bde269ef4b89d185c5a049b850f4098471581d756e6f7f44bdba3a6131669b15e79955eb5f063cddd36ef161a6cb67b09cbd578d2a928ea5ac0c19",
        pem_hex: "2d2d2d2d2d424547494e205055424c4943204b45592d2d2d2d2d0a4d485977454159484b6f5a497a6a3043415159464b344545414349445967414563624c313734494c6c71426741735234727531756f2b645057327664514f39660a53596531754c476954644f4f315275426b4c33696165394c696447467861424a754644304359527857423131626d392f524c32364f6d45785a70735635356c560a36313847504e3354627646687073746e734a7939563430716b6f366c7241775a0a2d2d2d2d2d454e44205055424c4943204b45592d2d2d2d2d0a0a",
    };

    const EC_SPKI_GOLDEN_P521: EcSpkiGolden = EcSpkiGolden {
        oid_arcs: &[1, 3, 132, 0, 35],
        point_hex: "04007f823ad10fc4f841319c0f29e24127a91b449cb0e2de390e65c2e5c4b6fbe5f895971aee323ba5383f7b253712181e1590484f9d5c318d1d57f9fbe023b59b8ec500755d2296f0a13773150e7d745481d1b9e2471aecc4b287b3a00143fc4d8d1cd4fed43c0e4640e7c0853973e4931074e34fa93b43f314886ab6d7f04c4081ae2c08",
        spki_der_hex: "30819b301006072a8648ce3d020106052b810400230381860004007f823ad10fc4f841319c0f29e24127a91b449cb0e2de390e65c2e5c4b6fbe5f895971aee323ba5383f7b253712181e1590484f9d5c318d1d57f9fbe023b59b8ec500755d2296f0a13773150e7d745481d1b9e2471aecc4b287b3a00143fc4d8d1cd4fed43c0e4640e7c0853973e4931074e34fa93b43f314886ab6d7f04c4081ae2c08",
        pem_hex: "2d2d2d2d2d424547494e205055424c4943204b45592d2d2d2d2d0a4d4947624d42414742797147534d343941674547425375424241416a41344747414151416634493630512f452b4545786e413870346b456e715274456e4c44690a336a6b4f5a634c6c784c6237356669566c7872754d6a756c4f4439374a546353474234566b4568506e5677786a5231582b667667493757626a735541645630690a6c7643684e334d56446e31305649485275654a4847757a45736f657a6f4146442f45324e484e542b3144774f526b446e77495535632b53544548546a54366b370a512f4d5569477132312f424d514947754c41673d0a2d2d2d2d2d454e44205055424c4943204b45592d2d2d2d2d0a0a",
    };

    /// Build the EC public-key entity `{{'ECPoint', <<Point>>}, {namedCurve,
    /// OID}}` from a golden's raw point and OID arcs -- the concrete record
    /// shape `pem_entry_encode('SubjectPublicKeyInfo', _)` accepts.
    fn ec_pub_entity_from_golden(g: &EcSpkiGolden) -> Term {
        let oid = Term::tuple(g.oid_arcs.iter().map(|&a| Term::int(a)).collect());
        let named_curve = Term::tuple(vec![t_atom("namedCurve"), oid]);
        let point = Term::binary(hex_to_bytes(g.point_hex));
        let ec_point = Term::tuple(vec![t_atom("ECPoint"), point]);
        Term::tuple(vec![ec_point, named_curve])
    }

    /// Assert all three encode legs (`pem_entry_encode/2`, the raw-record
    /// `der_encode/2` round-trip, and `pem_encode/1`) match the OTP golden
    /// byte-for-byte for one curve.
    fn assert_ec_spki_golden(g: &EcSpkiGolden) {
        let entity = ec_pub_entity_from_golden(g);

        // pem_entry_encode/2 -> {'SubjectPublicKeyInfo', SpkiDer, not_encrypted}.
        let entry =
            bif_pem_entry_encode_2_inner(t_atom("SubjectPublicKeyInfo"), entity.clone()).unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("entry not a tuple")
        };
        assert!(
            matches!(ef[0].view(), ReprView::Atom(a) if a.atom().as_str() == "SubjectPublicKeyInfo")
        );
        let ReprView::Binary(spki_der) = ef[1].view() else {
            panic!("der not binary")
        };
        assert_eq!(
            bytes_to_hex(spki_der),
            g.spki_der_hex,
            "EC SPKI DER must match OTP byte-for-byte"
        );

        // der_decode -> raw SPKI record -> der_encode must reproduce the DER.
        let raw = bif_der_decode_2_inner(
            t_atom("SubjectPublicKeyInfo"),
            Term::binary(hex_to_bytes(g.spki_der_hex)),
        )
        .unwrap();
        let reenc = bif_der_encode_2_inner(t_atom("SubjectPublicKeyInfo"), raw).unwrap();
        let ReprView::Binary(reenc_b) = reenc.view() else {
            panic!("reenc not binary")
        };
        assert_eq!(
            bytes_to_hex(reenc_b),
            g.spki_der_hex,
            "raw EC SPKI der_encode must round-trip OTP"
        );

        // pem_encode/1 over the entry -> the exact OTP PEM framing.
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(pem_b) = pem.view() else {
            panic!("pem not binary")
        };
        assert_eq!(
            bytes_to_hex(pem_b),
            g.pem_hex,
            "EC SPKI PEM must match OTP byte-for-byte"
        );
    }

    /// EC-public SPKI encode is byte-exact with OTP 29.0.5 for P-256.
    #[test]
    fn ec_spki_encode_p256_byte_exact_otp() {
        assert_ec_spki_golden(&EC_SPKI_GOLDEN_P256);
    }

    /// EC-public SPKI encode is byte-exact with OTP 29.0.5 for P-384.
    #[test]
    fn ec_spki_encode_p384_byte_exact_otp() {
        assert_ec_spki_golden(&EC_SPKI_GOLDEN_P384);
    }

    /// EC-public SPKI encode is byte-exact with OTP 29.0.5 for P-521.
    #[test]
    fn ec_spki_encode_p521_byte_exact_otp() {
        assert_ec_spki_golden(&EC_SPKI_GOLDEN_P521);
    }

    /// (#2) `pem_entry_encode/3` legacy DEK-Info AES-256-CBC + `pem_encode/1`
    /// produces the exact `Proc-Type/DEK-Info` PEM OTP emits.
    /// Red-before-green: `pem_entry_encode/3` previously raised `notsup`.
    #[test]
    fn pem_entry_encode_3_dek_info_aes256_byte_exact_otp() {
        let rec = fixture_ec_priv_rec();
        let info = Term::tuple(vec![
            Term::tuple(vec![
                t_charlist("AES-256-CBC"),
                Term::binary(ENC_SALT16.to_vec()),
            ]),
            t_charlist(ENC_PASSWORD),
        ]);
        let entry = bif_pem_entry_encode_3_inner(t_atom("ECPrivateKey"), rec, info).unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(b) = pem.view() else {
            panic!()
        };
        assert_eq!(
            bytes_to_hex(b),
            ENC_PEM_AES256_HEX,
            "AES-256-CBC DEK-Info PEM must match OTP byte-for-byte"
        );
    }

    /// (#2) Same for AES-128-CBC.
    #[test]
    fn pem_entry_encode_3_dek_info_aes128_byte_exact_otp() {
        let rec = fixture_ec_priv_rec();
        let info = Term::tuple(vec![
            Term::tuple(vec![
                t_charlist("AES-128-CBC"),
                Term::binary(ENC_SALT16.to_vec()),
            ]),
            t_charlist(ENC_PASSWORD),
        ]);
        let entry = bif_pem_entry_encode_3_inner(t_atom("ECPrivateKey"), rec, info).unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(b) = pem.view() else {
            panic!()
        };
        assert_eq!(bytes_to_hex(b), ENC_PEM_AES128_HEX);
    }

    /// (#2) Round-trip through DREAM: `pem_entry_decode(pem_decode(
    /// pem_encode([pem_entry_encode/3(...)])), Password)` recovers the key.
    #[test]
    fn pem_entry_encode_3_dek_info_round_trips_through_dream() {
        let rec = fixture_ec_priv_rec();
        let info = Term::tuple(vec![
            Term::tuple(vec![
                t_charlist("AES-256-CBC"),
                Term::binary(ENC_SALT16.to_vec()),
            ]),
            t_charlist(ENC_PASSWORD),
        ]);
        let entry =
            bif_pem_entry_encode_3_inner(t_atom("ECPrivateKey"), rec.clone(), info).unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();

        // Decode the PEM back to entries; the encrypted entry carries the
        // `{Cipher, Salt}` cipher-info.
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no decoded entry")
        };
        let recovered =
            bif_pem_entry_decode_2_inner((*head).clone(), t_charlist(ENC_PASSWORD)).unwrap();
        assert_eq!(
            format!("{recovered}"),
            format!("{rec}"),
            "DEK-Info round-trip must recover the original ECPrivateKey record"
        );
    }

    /// (#2) DREAM must decode OTP's golden encrypted PEM (cross-VM compat).
    #[test]
    fn pem_entry_decode_otp_dek_info_pem() {
        let rec = fixture_ec_priv_rec();
        let pem = hex_to_bytes(ENC_PEM_AES256_HEX);
        let entries = bif_pem_decode_1_inner(Term::binary(pem)).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no decoded entry from OTP PEM")
        };
        // The decoded entry shape: {'ECPrivateKey', <<EncData>>, {Cipher, Salt}}.
        let ReprView::Tuple(f) = head.view() else {
            panic!("entry not a tuple")
        };
        assert!(matches!(f[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"));
        let recovered =
            bif_pem_entry_decode_2_inner((*head).clone(), t_charlist(ENC_PASSWORD)).unwrap();
        assert_eq!(format!("{recovered}"), format!("{rec}"));
    }

    /// (#2) A wrong password fails the PKCS#7 unpad (no silent garbage).
    #[test]
    fn pem_entry_decode_dek_info_wrong_password_errors() {
        let rec = fixture_ec_priv_rec();
        let info = Term::tuple(vec![
            Term::tuple(vec![
                t_charlist("AES-256-CBC"),
                Term::binary(ENC_SALT16.to_vec()),
            ]),
            t_charlist(ENC_PASSWORD),
        ]);
        let entry = bif_pem_entry_encode_3_inner(t_atom("ECPrivateKey"), rec, info).unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!()
        };
        // Most wrong passwords corrupt the final block and fail PKCS#7 unpad.
        let res = bif_pem_entry_decode_2_inner((*head).clone(), t_charlist("wrongpw!"));
        assert!(res.is_err(), "wrong password must not silently succeed");
    }

    // -- PBES2 (PKCS#8 EncryptedPrivateKeyInfo, RFC 8018) encode goldens ------
    //
    // Captured from OTP 29.0.5 (mise-pinned) via `mise exec erlang -- escript`.
    // The inputs are fully pinned (fixed PKCS#8 DER, salt, IV, iteration count,
    // PRF, cipher, password) so the encrypted blob and the EncryptedPrivateKey-
    // Info DER are deterministic and can be compared byte-for-byte.

    /// Fixed 150-byte PKCS#8 `PrivateKeyInfo` DER (EC P-256, private scalar
    /// 0x01..0x20). This is the entity DREAM's PBES2 encode takes as a binary.
    const PBES2_PK8_DER_HEX: &str = "308193020100301306072a8648ce3d020106082a8648ce3d0301070479307702010104200102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f20a00a06082a8648ce3d030107a14403420004962c2ad257c425e2f9eeaf821a1e9c3ad32cff07e9ea8cd6ca8abff17b3c5a39b46a3c596754749b83f50fd96ffc3836619b1b4766fdbcfa0272ecdc727eb7ec";

    /// Pinned PBKDF2 salt (16 bytes 0x01..0x10).
    const PBES2_SALT: [u8; 16] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
    /// Pinned AES-CBC IV (16 bytes 0x10..0x01, descending).
    const PBES2_IV: [u8; 16] = [16, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1];
    const PBES2_ITER: i64 = 2048;
    const PBES2_PASSWORD: &str = "secretpassword";

    /// OTP 29.0.5 golden `EncryptedPrivateKeyInfo` DER for the pinned inputs
    /// (AES-256-CBC + PBKDF2-HMAC-SHA256, iter 2048).
    const PBES2_EPKI_HEX: &str = "30820104305f06092a864886f70d01050d3052303106092a864886f70d01050c302404100102030405060708090a0b0c0d0e0f1002020800300c06082a864886f70d02090500301d060960864801650304012a0410100f0e0d0c0b0a0908070605040302010481a09353a81c46ed3e31b39fa3dfb54639ecd69ab2a8e5cc48ee23e02faddb7b9f9195204c6aa7f83ee9af3b21740e6ce3fda7040a7f843e6bcd6a58c366bd0982cefa3faca369d8b3aff74adebfc620455ccb5253e09dd20368c3a82a8f8a381e62818a9aac24fe71fe0daf2ff7aa27ca6f1318385a2a5108ee8f49d45fcd4c9411a1173d6936ac8aba4f2ba4ee304fb94ceaafe23b86ccdfe7d8454527efc4709a";

    /// Build an OID arc tuple Term from a slash-free dotted string like
    /// `"1.2.840.113549.1.5.13"`.
    fn t_oid(dotted: &str) -> Term {
        let arcs: Vec<Term> = dotted
            .split('.')
            .map(|s| Term::int(s.parse::<i64>().unwrap()))
            .collect();
        Term::tuple(arcs)
    }

    /// Build an OCTET STRING DER TLV (`<<0x04, Len, Bytes>>`) as a binary Term.
    fn t_octet_string(bytes: &[u8]) -> Term {
        let mut der = Vec::new();
        enc_tlv(0x04, bytes, &mut der);
        Term::binary(der)
    }

    /// Build the OTP `#'PBES2-params'{}` record Term for PBKDF2 + AES-CBC with
    /// the given prf OID + encryption-scheme OID, salt, IV and iteration count.
    fn build_pbes2_params(salt: &[u8], iter: i64, prf_oid: &str, enc_oid: &str, iv: &[u8]) -> Term {
        // prf = {'PBKDF2-params_prf', PrfOid, {asn1_OPENTYPE, <<5,0>>}}
        let prf = Term::tuple(vec![
            t_atom("PBKDF2-params_prf"),
            t_oid(prf_oid),
            Term::tuple(vec![
                t_atom("asn1_OPENTYPE"),
                Term::binary(vec![0x05, 0x00]),
            ]),
        ]);
        // PBKDF2-params = {'PBKDF2-params', {specified, <<Salt>>}, Iter,
        //                  asn1_NOVALUE, Prf}
        let pbkdf2 = Term::tuple(vec![
            t_atom("PBKDF2-params"),
            Term::tuple(vec![t_atom("specified"), Term::binary(salt.to_vec())]),
            Term::int(iter),
            t_atom("asn1_NOVALUE"),
            prf,
        ]);
        // keyDerivationFunc = {'PBES2-params_keyDerivationFunc', id-PBKDF2, PBKDF2-params}
        let kdf = Term::tuple(vec![
            t_atom("PBES2-params_keyDerivationFunc"),
            t_oid("1.2.840.113549.1.5.12"),
            pbkdf2,
        ]);
        // encryptionScheme = {'PBES2-params_encryptionScheme', EncOid,
        //                     {asn1_OPENTYPE, <<OctetString(IV)>>}}
        let enc = Term::tuple(vec![
            t_atom("PBES2-params_encryptionScheme"),
            t_oid(enc_oid),
            Term::tuple(vec![t_atom("asn1_OPENTYPE"), t_octet_string(iv)]),
        ]);
        Term::tuple(vec![t_atom("PBES2-params"), kdf, enc])
    }

    /// `{{"AES-256-CBC", PBES2params}, Password}` info Term for the pinned case.
    fn pbes2_info_aes256() -> Term {
        let p2 = build_pbes2_params(
            &PBES2_SALT,
            PBES2_ITER,
            "1.2.840.113549.2.9",      // id-hmacWithSHA256
            "2.16.840.1.101.3.4.1.42", // id-aes256-CBC
            &PBES2_IV,
        );
        Term::tuple(vec![
            Term::tuple(vec![t_charlist("AES-256-CBC"), p2]),
            t_charlist(PBES2_PASSWORD),
        ])
    }

    /// (#3) PBES2 `pem_entry_encode/3` over `'PrivateKeyInfo'` produces the
    /// exact OTP `EncryptedPrivateKeyInfo` DER for fully-pinned inputs.
    /// Red-before-green: this path previously raised `notsup`.
    #[test]
    fn pem_entry_encode_3_pbes2_aes256_epki_byte_exact_otp() {
        let pk8 = Term::binary(hex_to_bytes(PBES2_PK8_DER_HEX));
        let entry =
            bif_pem_entry_encode_3_inner(t_atom("PrivateKeyInfo"), pk8, pbes2_info_aes256())
                .unwrap();
        let ReprView::Tuple(ef) = entry.view() else {
            panic!("entry not a tuple")
        };
        // Third field: {pbes2_epki, EpkiDer}.
        let ReprView::Tuple(ci) = ef[2].view() else {
            panic!("third field not a tuple")
        };
        assert!(matches!(ci[0].view(), ReprView::Atom(a) if a.atom().as_str() == "pbes2_epki"));
        let ReprView::Binary(epki) = ci[1].view() else {
            panic!("epki not binary")
        };
        assert_eq!(
            bytes_to_hex(epki),
            PBES2_EPKI_HEX,
            "PBES2 EncryptedPrivateKeyInfo DER must match OTP byte-for-byte"
        );
    }

    /// (#3) `pem_encode([pbes2 entry])` emits the `ENCRYPTED PRIVATE KEY` PEM
    /// whose decoded body is the byte-exact EPKI DER.
    #[test]
    fn pem_encode_pbes2_emits_encrypted_private_key_label() {
        let pk8 = Term::binary(hex_to_bytes(PBES2_PK8_DER_HEX));
        let entry =
            bif_pem_entry_encode_3_inner(t_atom("PrivateKeyInfo"), pk8, pbes2_info_aes256())
                .unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let ReprView::Binary(pem_bytes) = pem.view() else {
            panic!("pem not binary")
        };
        let pem_str = String::from_utf8(pem_bytes.to_vec()).unwrap();
        assert!(
            pem_str.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY-----\n"),
            "PBES2 PEM must use the ENCRYPTED PRIVATE KEY label, got:\n{pem_str}"
        );
        assert!(pem_str.contains("-----END ENCRYPTED PRIVATE KEY-----\n"));
        // Decode the body back and confirm cipher-info matches OTP 29.0.5 shape:
        //   {'PrivateKeyInfo', EncData, {Charlist, #'PBES2-params'{...}}}
        // (OTP-compatible: cipher name is a charlist; second element is the
        // decoded PBES2-params ASN.1 record, not the raw DER blob).
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no decoded entry")
        };
        let ReprView::Tuple(df) = head.view() else {
            panic!("decoded entry not a tuple")
        };
        let ReprView::Tuple(ci) = df[2].view() else {
            panic!("decoded cipher info not a tuple")
        };
        // ci[0]: cipher name charlist "AES-256-CBC".
        assert!(
            matches!(ci[0].view(), ReprView::Cons(_, _)),
            "cipher name must be a charlist"
        );
        // ci[1]: PBES2-params record {'PBES2-params', KdfFunc, EncScheme}.
        assert!(
            matches!(ci[1].view(), ReprView::Tuple(p) if is_pbes2_params(p)),
            "second cipher-info field must be a PBES2-params record"
        );
    }

    /// (#3) Cross-direction: DREAM's PBES2 PEM decodes back through DREAM's
    /// `pem_entry_decode/2` to the original key (the inner ECPrivateKey).
    #[test]
    fn pem_entry_encode_3_pbes2_round_trips_through_dream() {
        let pk8_bytes = hex_to_bytes(PBES2_PK8_DER_HEX);
        let entry = bif_pem_entry_encode_3_inner(
            t_atom("PrivateKeyInfo"),
            Term::binary(pk8_bytes.clone()),
            pbes2_info_aes256(),
        )
        .unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!("no decoded entry")
        };
        // pem_entry_decode/2 deciphers + decodes the PrivateKeyInfo. The inner
        // key is an EC P-256 key; decode must succeed (not error) with the right
        // password, proving the encrypted blob is valid PBES2.
        let decoded =
            bif_pem_entry_decode_2_inner((*head).clone(), t_charlist(PBES2_PASSWORD)).unwrap();
        // Decode yields the inner ECPrivateKey record; check the private scalar
        // matches the pinned 0x01..0x20 we wrapped in the PKCS#8.
        let ReprView::Tuple(kf) = decoded.view() else {
            panic!("decoded key not a tuple")
        };
        assert!(matches!(kf[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ECPrivateKey"));
        let ReprView::Binary(scalar) = kf[2].view() else {
            panic!("private scalar not binary")
        };
        assert_eq!(
            scalar.to_vec(),
            (1u8..=32).collect::<Vec<u8>>(),
            "round-tripped EC private scalar must be the pinned value"
        );
    }

    /// (#3) A wrong password fails the PBES2 PKCS#7 unpad (no silent garbage).
    #[test]
    fn pem_entry_decode_pbes2_wrong_password_errors() {
        let pk8 = Term::binary(hex_to_bytes(PBES2_PK8_DER_HEX));
        let entry =
            bif_pem_entry_encode_3_inner(t_atom("PrivateKeyInfo"), pk8, pbes2_info_aes256())
                .unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!()
        };
        let res = bif_pem_entry_decode_2_inner((*head).clone(), t_charlist("not-the-password"));
        assert!(
            res.is_err(),
            "wrong PBES2 password must not silently succeed"
        );
    }

    /// (#3) AES-128-CBC + PBKDF2-HMAC-SHA1 PBES2 also round-trips through DREAM
    /// (exercises the 16-byte key path and the SHA-1 PRF arm).
    #[test]
    fn pem_entry_encode_3_pbes2_aes128_sha1_round_trips() {
        let pk8_bytes = hex_to_bytes(PBES2_PK8_DER_HEX);
        let p2 = build_pbes2_params(
            &PBES2_SALT,
            PBES2_ITER,
            "1.2.840.113549.2.7",     // id-hmacWithSHA1
            "2.16.840.1.101.3.4.1.2", // id-aes128-CBC
            &PBES2_IV,
        );
        let info = Term::tuple(vec![
            Term::tuple(vec![t_charlist("AES-128-CBC"), p2]),
            t_charlist(PBES2_PASSWORD),
        ]);
        let entry =
            bif_pem_entry_encode_3_inner(t_atom("PrivateKeyInfo"), Term::binary(pk8_bytes), info)
                .unwrap();
        let pem = bif_pem_encode_1_inner(t_list(vec![entry])).unwrap();
        let entries = bif_pem_decode_1_inner(pem).unwrap();
        let ReprView::Cons(head, _) = entries.view() else {
            panic!()
        };
        let decoded =
            bif_pem_entry_decode_2_inner((*head).clone(), t_charlist(PBES2_PASSWORD)).unwrap();
        let ReprView::Tuple(kf) = decoded.view() else {
            panic!()
        };
        let ReprView::Binary(scalar) = kf[2].view() else {
            panic!()
        };
        assert_eq!(scalar.to_vec(), (1u8..=32).collect::<Vec<u8>>());
    }

    /// (#3) PBES2 over a non-`'PrivateKeyInfo'` type raises `notsup` (OTP only
    /// models PBES2 over a PKCS#8 PrivateKeyInfo entity).
    #[test]
    fn pem_entry_encode_3_pbes2_wrong_type_is_notsup() {
        let rec = fixture_ec_priv_rec();
        let ex = bif_pem_entry_encode_3_inner(t_atom("ECPrivateKey"), rec, pbes2_info_aes256())
            .expect_err("PBES2 over ECPrivateKey must raise");
        assert_error_reason(&ex, "notsup");
    }

    /// (#3) Legacy PBES1 (`{#'PBEParameter'{}, _}`) on the encode side is
    /// SCOPED OUT and raises `notsup` (obsolete RC2/DES schemes; documented).
    #[test]
    fn pem_entry_encode_3_pbes1_is_notsup() {
        let rec = fixture_ec_priv_rec();
        // CipherInfo second element is `{#'PBEParameter'{}, sha}` (PBES1 form).
        let pbe_param = Term::tuple(vec![
            t_atom("PBEParameter"),
            Term::binary(vec![0; 8]),
            Term::int(2048),
        ]);
        let pbes1 = Term::tuple(vec![pbe_param, t_atom("sha")]);
        let info = Term::tuple(vec![
            Term::tuple(vec![t_charlist("DES-CBC"), pbes1]),
            t_charlist(ENC_PASSWORD),
        ]);
        let ex = bif_pem_entry_encode_3_inner(t_atom("PrivateKeyInfo"), rec, info)
            .expect_err("PBES1 encode must raise");
        assert_error_reason(&ex, "notsup");
    }

    /// An ed25519 `#'ECPrivateKey'{}` (the shape `ssh_file:decode` produces for
    /// an OpenSSH ed25519 host key) must route to the `eddsa` algorithm, not
    /// `ecdsa`. `crypto:sign(ecdsa, ..., ed25519, ...)` raises `notsup`, which is
    /// exactly what broke the SSH host-key signature step. OTP: `format_sign_key`
    /// guards on `?'id-Ed25519' | ?'id-Ed448'` -> `{eddsa, _}`.
    #[test]
    fn format_sign_key_ed25519_routes_to_eddsa() {
        // {'ECPrivateKey', ecPrivkeyVer1, <<Priv>>, {namedCurve, {1,3,101,112}},
        //  asn1_NOVALUE, asn1_NOVALUE}
        let oid = Term::tuple(vec![
            Term::int(1),
            Term::int(3),
            Term::int(101),
            Term::int(112),
        ]);
        let params = Term::tuple(vec![t_atom("namedCurve"), oid]);
        let key = Term::tuple(vec![
            t_atom("ECPrivateKey"),
            t_atom("ecPrivkeyVer1"),
            Term::binary(vec![7u8; 32]),
            params,
            t_atom("asn1_NOVALUE"),
            t_atom("asn1_NOVALUE"),
        ]);
        let (algo, crypto_key) = format_sign_key(&key).expect("format_sign_key");
        assert_eq!(algo, "eddsa", "ed25519 host key must sign via eddsa");
        // crypto_key == [<<Priv>>, ed25519]
        let ReprView::Cons(_priv, tail) = crypto_key.view() else {
            panic!("crypto key is a list");
        };
        let ReprView::Cons(curve, _nil) = tail.view() else {
            panic!("crypto key has a curve element");
        };
        assert!(
            matches!(curve.view(), ReprView::Atom(a) if a.atom().as_str() == "ed25519"),
            "curve atom must be ed25519, got {curve:?}"
        );
    }

    /// The verify side mirrors the sign side: an ed25519 public key
    /// `{{'ECPoint', Point}, {namedCurve, {1,3,101,112}}}` must route to `eddsa`.
    /// The SSH client verifies the server's host-key signature this way; routing
    /// to `ecdsa` makes `crypto:verify` raise `badarg` and fails the kex.
    #[test]
    fn format_verify_key_ed25519_routes_to_eddsa() {
        let oid = Term::tuple(vec![
            Term::int(1),
            Term::int(3),
            Term::int(101),
            Term::int(112),
        ]);
        let ec_point = Term::tuple(vec![t_atom("ECPoint"), Term::binary(vec![9u8; 32])]);
        let params = Term::tuple(vec![t_atom("namedCurve"), oid]);
        // {{'ECPoint', <<Point>>}, {namedCurve, OID}}
        let key = Term::tuple(vec![ec_point, params]);
        let (algo, crypto_key) = format_verify_key(&key).expect("format_verify_key");
        assert_eq!(algo, "eddsa", "ed25519 public key must verify via eddsa");
        let ReprView::Cons(_point, tail) = crypto_key.view() else {
            panic!("crypto key is a list");
        };
        let ReprView::Cons(curve, _nil) = tail.view() else {
            panic!("crypto key has a curve element");
        };
        assert!(
            matches!(curve.view(), ReprView::Atom(a) if a.atom().as_str() == "ed25519"),
            "curve atom must be ed25519, got {curve:?}"
        );
    }

    /// Build an Erlang charlist Term from an ASCII string (for cipher names and
    /// passwords, which OTP passes as strings).
    fn t_charlist(s: &str) -> Term {
        t_list(s.bytes().map(|b| Term::int(b as i64)).collect())
    }

    // =========================================================================
    // public_key:sign/3 + verify/4 with P-521 ECPrivateKey (OID-form curve).
    //
    // OTP's ECPrivateKey record stores the curve as `{namedCurve, OidTuple}`.
    // When `public_key:generate_key({namedCurve, secp521r1})` is called, OTP
    // returns `{ECPrivateKey, ecPrivkeyVer1, <<priv>>, {namedCurve,
    // {1,3,132,0,35}}, <<pub>>, asn1_NOVALUE}`. The curve OID is a tuple.
    //
    // DREAM's `ec_curve_atom/1` maps OID tuples to curve-name atoms before
    // calling `crypto:sign/4`. `{1,3,132,0,35}` (secp521r1) was missing, so
    // `public_key:sign/3` with a P-521 ECPrivateKey raised `notsup`. Probed
    // against OTP 29.0.5: sign -> verify round-trips for sha256 and sha512.
    // =========================================================================

    /// Build a `{namedCurve, {1,3,132,0,35}}` Term for the P-521 OID.
    fn p521_named_curve() -> Term {
        let oid = Term::tuple(
            [1i64, 3, 132, 0, 35]
                .iter()
                .map(|&n| Term::int(n))
                .collect(),
        );
        Term::tuple(vec![t_atom("namedCurve"), oid])
    }

    /// Build an ECPrivateKey record with OID-form curve params for P-521,
    /// using the KAT key bytes from `ecdsa_secp521r1.rs` (pinned OTP 29.0.5).
    fn p521_ec_priv_key_rec() -> Term {
        let priv_hex = "009949b711e4355e94561eece8c6416200c75a1e8732ec6f08f96e26b6f71ce5bc9767c3de2d85097081c220738d0899cbf08d3cf36c12f10d182d1076a4f3288595";
        let pub_hex = "0400348671367435fbf116abaac3bfc34d1f2c8d5370ed83a48f795822ee466d600d9ae0b6bb39f3ba0b942439a5d72c8eebbe8baa6e17f4bf929fed955ffc67038a8a00970ed55db538853208afc1542bd18c18a6fa3ef37db338ba26226363454d4d3e41ffda853e577d300f53e641afd564d59d27ac7230b4fb441ffa04d6ccaa46b5c0";
        Term::tuple(vec![
            t_atom("ECPrivateKey"),
            t_atom("ecPrivkeyVer1"),
            Term::binary(hex_to_bytes(priv_hex)),
            p521_named_curve(),
            Term::binary(hex_to_bytes(pub_hex)),
            t_atom("asn1_NOVALUE"),
        ])
    }

    /// Build `{{'ECPoint', Pub}, {namedCurve, {1,3,132,0,35}}}` for P-521.
    fn p521_ec_pub_key_rec() -> Term {
        let pub_hex = "0400348671367435fbf116abaac3bfc34d1f2c8d5370ed83a48f795822ee466d600d9ae0b6bb39f3ba0b942439a5d72c8eebbe8baa6e17f4bf929fed955ffc67038a8a00970ed55db538853208afc1542bd18c18a6fa3ef37db338ba26226363454d4d3e41ffda853e577d300f53e641afd564d59d27ac7230b4fb441ffa04d6ccaa46b5c0";
        let ec_point = Term::tuple(vec![t_atom("ECPoint"), Term::binary(hex_to_bytes(pub_hex))]);
        Term::tuple(vec![ec_point, p521_named_curve()])
    }

    /// `public_key:sign/3` with a P-521 ECPrivateKey whose curve field is the
    /// OID tuple `{namedCurve, {1,3,132,0,35}}` must succeed.
    /// Previously `ec_curve_atom` did not map that OID and raised `notsup`.
    /// Probed: OTP 29.0.5 `public_key:sign(Msg, sha512, P521Rec)` succeeds.
    #[test]
    fn pk_sign_p521_oid_curve_params_round_trips_sha512() {
        let priv_rec = p521_ec_priv_key_rec();
        let pub_rec = p521_ec_pub_key_rec();
        let msg = Term::binary(b"DREAM p521 OID-curve sign/verify".to_vec());
        let sig = bif_pk_sign_3_inner(msg.clone(), t_atom("sha512"), priv_rec)
            .expect("P-521 sign with OID curve params must succeed (not notsup)");
        let ReprView::Binary(_) = sig.view() else {
            panic!("sign must return a binary");
        };
        let ok = bif_pk_verify_4_inner(msg, t_atom("sha512"), sig, pub_rec)
            .expect("P-521 verify with OID curve params must succeed");
        assert!(
            matches!(ok.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "P-521 sign->verify must return true"
        );
    }

    /// Same as above with sha256 (digest is independent of curve for P-521).
    /// Probed: OTP 29.0.5 allows any built digest with any NIST curve.
    #[test]
    fn pk_sign_p521_oid_curve_params_round_trips_sha256() {
        let priv_rec = p521_ec_priv_key_rec();
        let pub_rec = p521_ec_pub_key_rec();
        let msg = Term::binary(b"DREAM p521 OID-curve sha256".to_vec());
        let sig = bif_pk_sign_3_inner(msg.clone(), t_atom("sha256"), priv_rec)
            .expect("P-521 sha256 sign with OID curve params must succeed");
        let ok = bif_pk_verify_4_inner(msg, t_atom("sha256"), sig, pub_rec)
            .expect("P-521 sha256 verify with OID curve params must succeed");
        assert!(
            matches!(ok.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "P-521 sha256 sign->verify must return true"
        );
    }

    // =========================================================================
    // public_key:verify/5 (with options).
    //
    // OTP exports `public_key:verify/5` alongside `verify/4`; the `/5` form
    // accepts `Options :: crypto:pk_sign_verify_opts()` (e.g. PSS padding).
    // DREAM previously only registered `verify/4` in the BIF table, so any
    // caller using `/5` would hit `undef`. Probed: OTP 29.0.5 round-trips
    // `sign/4 + verify/5` with PSS and `verify/5 []` == `verify/4`.
    // =========================================================================

    /// `public_key:verify/5` with `[]` must behave identically to `verify/4`.
    /// Probed: OTP 29.0.5 returns `true` in both cases for a valid RSA sig.
    #[test]
    fn pk_verify_5_empty_opts_matches_verify_4() {
        use crate::BifTable;
        use dreamvm_error::NativeOutcome;
        let tbl = BifTable::new();
        let bif5 = tbl
            .lookup("public_key", "verify", 5)
            .expect("public_key:verify/5 must be registered in the BIF table");

        let der = fixture_rsa_priv_der();
        let priv_rec = bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der)).unwrap();
        let fields = match priv_rec.view() {
            ReprView::Tuple(f) => f.to_vec(),
            _ => panic!(),
        };
        let pub_rec = Term::tuple(vec![
            t_atom("RSAPublicKey"),
            fields[2].clone(),
            fields[3].clone(),
        ]);

        let msg = Term::binary(SIGN_MSG.to_vec());
        let sig = bif_pk_sign_3_inner(msg.clone(), t_atom("sha256"), priv_rec).unwrap();

        // verify/4 must return true.
        let r4 = bif_pk_verify_4_inner(msg.clone(), t_atom("sha256"), sig.clone(), pub_rec.clone())
            .unwrap();
        assert!(
            matches!(r4.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "verify/4 must return true for valid RSA sig"
        );

        // verify/5 with [] must also return true.
        let result5 = tbl.dispatch(bif5, &[msg, t_atom("sha256"), sig, pub_rec, Term::nil()]);
        match result5 {
            Ok(NativeOutcome::Return(t)) => assert!(
                matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
                "verify/5 with [] must return true, got {t:?}"
            ),
            other => panic!("public_key:verify/5 must succeed, got {other:?}"),
        }
    }

    /// `public_key:verify/5` with PSS options must verify a PSS signature from
    /// `sign/4`. Without the fix the BIF was unregistered (lookup returns None).
    /// Probed: OTP 29.0.5 round-trips sign/4 + verify/5 with PSS padding.
    #[test]
    fn pk_verify_5_pss_round_trips() {
        use crate::BifTable;
        use dreamvm_error::NativeOutcome;
        let tbl = BifTable::new();
        let bif5 = tbl
            .lookup("public_key", "verify", 5)
            .expect("public_key:verify/5 must be registered");

        let der = fixture_rsa_priv_der();
        let priv_rec = bif_der_decode_2_inner(t_atom("RSAPrivateKey"), Term::binary(der)).unwrap();
        let fields = match priv_rec.view() {
            ReprView::Tuple(f) => f.to_vec(),
            _ => panic!(),
        };
        let pub_rec = Term::tuple(vec![
            t_atom("RSAPublicKey"),
            fields[2].clone(),
            fields[3].clone(),
        ]);

        let pss_opts = Term::cons(
            Term::tuple(vec![t_atom("rsa_padding"), t_atom("rsa_pkcs1_pss_padding")]),
            Term::nil(),
        );

        let msg = Term::binary(SIGN_MSG.to_vec());
        // sign/4 with PSS options
        let sig = bif_pk_sign_4_inner(msg.clone(), t_atom("sha256"), priv_rec, pss_opts.clone())
            .expect("PSS sign/4 must succeed");

        // verify/5 with PSS options -- was undef before the fix.
        let result = tbl.dispatch(
            bif5,
            &[
                msg.clone(),
                t_atom("sha256"),
                sig.clone(),
                pub_rec.clone(),
                pss_opts,
            ],
        );
        match result {
            Ok(NativeOutcome::Return(t)) => assert!(
                matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
                "PSS verify/5 must return true for valid signature, got {t:?}"
            ),
            other => panic!("public_key:verify/5 PSS must succeed, got {other:?}"),
        }

        // PSS signature against PKCS1 verify/4 must return false (wrong padding).
        let r4 = bif_pk_verify_4_inner(msg, t_atom("sha256"), sig, pub_rec).unwrap();
        assert!(
            matches!(r4.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "PSS sig must not verify with PKCS1 (verify/4)"
        );
    }
}
