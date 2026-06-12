//! `public_key:*` BIFs: PEM decode, DER decode, and signature verify.
//!
//! ## Scope (v0.6 #pk-1 / #pk-2 / #pk-3)
//!
//! - `public_key:pem_decode/1` (#pk-1)
//!   Parse a PEM binary into a list of `{Tag, DerBin, not_encrypted}` tuples.
//!   Backed by `rustls_pemfile::read_one_from_slice` iterating all PEM sections.
//!   Tags emitted: `'Certificate'`, `'RSAPrivateKey'`, `'SubjectPublicKeyInfo'`,
//!   `'PrivateKeyInfo'`, `'ECPrivateKey'`, `'CertificateList'`, `'CertificationRequest'`.
//!   OTP reference: `lib/public_key/src/public_key.erl:pem_decode/1`.
//!
//! - `public_key:pem_entry_decode/1,2` (#pk-1/#pk-2)
//!   Decode a single PEM entry `{Tag, DerBin, not_encrypted}` to an OTP record tuple.
//!   OTP reference: `lib/public_key/src/public_key.erl:pem_entry_decode/1,2`.
//!
//! - `public_key:der_decode/2` (#pk-2 / #pk-4)
//!   Decode DER bytes given an ASN.1 type atom.
//!   Supported: `'Certificate'`/`'OTPCertificate'`, `'RSAPublicKey'`, `'RSAPrivateKey'`,
//!   `'SubjectPublicKeyInfo'`, `'ECPrivateKey'`, `'PrivateKeyInfo'`.
//!   `'PrivateKeyInfo'` unwraps a PKCS#8 envelope and recurses: RSA -> `'RSAPrivateKey'`,
//!   EC -> `'ECPrivateKey'` with curve params from the outer wrapper.
//!   OTP reference: `lib/public_key/src/public_key.erl:der_decode/2` and
//!   `der_priv_key_decode/1`.
//!
//! - `public_key:verify/4` (#pk-3)
//!   Verify a digital signature using OTP key record shapes.
//!   OTP reference: `lib/public_key/src/public_key.erl:verify/4,5`, `format_verify_key/1`.
//!
//! ## OTP record shapes produced
//!
//! - `'RSAPublicKey'`:   `{'RSAPublicKey', Modulus::integer(), PublicExponent::integer()}`
//! - `'RSAPrivateKey'`:  `{'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}`
//! - `'ECPrivateKey'`:   `{'ECPrivateKey', ecPrivkeyVer1, PrivKey, {'namedCurve', OidTuple}, PubKey|asn1_NOVALUE, asn1_NOVALUE}`
//! - `'OTPCertificate'`: `{'OTPCertificate', OTPTBSCertificate, SigAlg, Sig}`
//!
//! OTP sources:
//! - `lib/public_key/include/public_key.hrl` (RSA record field names)
//! - `OTP-PKIX.asn1` (OTPCertificate / OTPTBSCertificate record shapes)
//!
//! ## Design notes
//!
//! - Sans-io; pure data transformation. No async, no I/O. Layer 6, per ADR 0002.
//! - `x509-parser` 0.18.x provides DER parsing for X.509 types.
//! - `rustls-pemfile` 2.x provides PEM section iteration via `read_one_from_slice`.
//! - `rsa` 0.9.x provides PKCS#1 RSA key DER decoding.
//! - `pkcs8` 0.10.x provides PKCS#8 PrivateKeyInfo / OneAsymmetricKey wrapper parsing.
//! - EC private key DER (SEC1) is decoded with a hand-coded minimal parser because
//!   neither `x509-parser` nor `rsa` exposes SEC1 private key parsing directly.

use std::sync::OnceLock;

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;
use num_bigint::BigUint;
use pkcs8::der::{Decode, Encode};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use rustls_pemfile::{Item, read_one_from_slice};
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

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

// ---------------------------------------------------------------------------
// Term helpers
// ---------------------------------------------------------------------------

/// Build a proper Erlang list from a `Vec<Term>`.
pub(crate) fn t_list(items: Vec<Term>) -> Term {
    items.into_iter().rev().fold(Term(Repr::Nil), |acc, head| {
        Term(Repr::Cons(Box::new((head, acc))))
    })
}

/// BigUint -> Term: `Int` for values <= i64::MAX, `BigInt` otherwise.
fn biguint_to_int(n: &BigUint) -> Term {
    if n.bits() <= 63 {
        let v: u64 = n.iter_u64_digits().next().unwrap_or(0);
        Term(Repr::Int(v as i64))
    } else {
        Term(Repr::BigInt(num_bigint::BigInt::from_biguint(
            num_bigint::Sign::Plus,
            n.clone(),
        )))
    }
}

/// Build `{Tag, Field1, ...}` OTP record tuple.
fn record(tag: &'static str, fields: Vec<Term>) -> Term {
    let mut v = Vec::with_capacity(1 + fields.len());
    v.push(Term::atom(Atom::from_utf8(tag.as_bytes()).expect("ascii")));
    v.extend(fields);
    Term(Repr::Tuple(v))
}

// ---------------------------------------------------------------------------
// BIF: public_key:pem_decode/1 (#pk-1)
// ---------------------------------------------------------------------------

/// `public_key:pem_decode(PemBin) -> [{Tag, DerBin, not_encrypted}]`
///
/// OTP source: `lib/public_key/src/public_key.erl:441-442`.
/// `pubkey_pem:decode/1` maps PEM header strings to ASN.1 type atoms; we do
/// the same via the `rustls_pemfile::Item` enum.
#[bif(module = "public_key", name = "pem_decode", arity = 1, cost = 20)]
pub fn bif_pem_decode_1(pem_bin: Term) -> Result<Term, Exception> {
    let pem_bytes = match &pem_bin.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let mut entries: Vec<Term> = Vec::new();
    let mut remaining: &[u8] = &pem_bytes;

    // Iterate over all PEM sections using the no-std slice API.
    loop {
        match read_one_from_slice(remaining) {
            Ok(None) => break,
            Err(_) => break, // malformed remainder -- stop here
            Ok(Some((item, rest))) => {
                remaining = rest;
                let (tag_str, der_bytes): (&'static str, Vec<u8>) = match item {
                    Item::X509Certificate(cert) => ("Certificate", cert.as_ref().to_vec()),
                    Item::SubjectPublicKeyInfo(spki) => {
                        ("SubjectPublicKeyInfo", spki.as_ref().to_vec())
                    }
                    Item::Pkcs1Key(key) => ("RSAPrivateKey", key.secret_pkcs1_der().to_vec()),
                    Item::Pkcs8Key(key) => ("PrivateKeyInfo", key.secret_pkcs8_der().to_vec()),
                    Item::Sec1Key(key) => ("ECPrivateKey", key.secret_sec1_der().to_vec()),
                    Item::Crl(crl) => ("CertificateList", crl.as_ref().to_vec()),
                    Item::Csr(csr) => ("CertificationRequest", csr.as_ref().to_vec()),
                    _ => continue, // skip unknown Item variants (non-exhaustive enum)
                };

                let tag = Term::atom(Atom::from_utf8(tag_str.as_bytes()).expect("ascii tag"));
                let der = Term(Repr::Binary(der_bytes));
                let not_enc = Term::atom(atom_not_encrypted().clone());
                entries.push(Term(Repr::Tuple(vec![tag, der, not_enc])));
            }
        }
    }

    Ok(t_list(entries))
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
/// to named-integer atoms. OTP probe (OTP 29.0.1):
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

/// `der_decode('SubjectPublicKeyInfo', Der)` -> inner public key.
///
/// OTP: `pem_entry_decode({'SubjectPublicKeyInfo', Der, _})` returns the
/// inner key (RSAPublicKey or ECPoint tuple).
fn decode_spki(der: &[u8]) -> Result<Term, Exception> {
    let (_, spki) = SubjectPublicKeyInfo::from_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let key_data = spki.subject_public_key.data.as_ref();

    match spki.parsed().ok() {
        Some(PublicKey::RSA(_)) => decode_rsa_pub_key(key_data),
        Some(PublicKey::EC(ec_point)) => {
            let point_bytes = ec_point.data().to_vec();
            let ec_point_term = Term(Repr::Tuple(vec![
                Term::atom(Atom::from_utf8(b"ECPoint").expect("ascii")),
                Term(Repr::Binary(point_bytes)),
            ]));
            let curve_term = spki_named_curve(&spki);
            Ok(Term(Repr::Tuple(vec![ec_point_term, curve_term])))
        }
        _ => Ok(Term(Repr::Binary(key_data.to_vec()))),
    }
}

fn spki_named_curve(spki: &SubjectPublicKeyInfo<'_>) -> Term {
    if let Some(params) = &spki.algorithm.parameters
        && let Ok(oid) = params.as_oid()
    {
        let oid_t = oid_bytes_to_term(oid.as_bytes());
        return Term(Repr::Tuple(vec![
            Term::atom(atom_named_curve().clone()),
            oid_t,
        ]));
    }
    Term::atom(atom_novalue().clone())
}

fn atom_two_prime() -> &'static Atom {
    static A: OnceLock<Atom> = OnceLock::new();
    // PKCS-1.asn1: PKCS1-Version ::= INTEGER { two-prime(0), multi(1) }
    // OTP's ASN.1 compiler decodes value 0 as the atom 'two-prime'.
    // OTP probe (OTP 29.0.1): element(2, public_key:generate_key({rsa,2048,65537})) -> 'two-prime'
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
                params_term = Term(Repr::Tuple(vec![
                    Term::atom(atom_named_curve().clone()),
                    oid_bytes_to_term(oid_bytes),
                ]));
            }
        } else if tag == 0xa1 {
            let (inner, adv) = der_ctx(&seq[pos..], 0xa1).map_err(|_| bad())?;
            pos += adv;
            if let Ok((bits, _)) = der_bit_str(inner) {
                pub_key_term = Term(Repr::Binary(bits.to_vec()));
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
            Term(Repr::Binary(priv_key_bytes.to_vec())),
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
                let curve_term = Term(Repr::Tuple(vec![
                    Term::atom(atom_named_curve().clone()),
                    oid_bytes_to_term(oid_content),
                ]));
                // Patch field index 3 (parameters) in the ECPrivateKey tuple.
                // Shape: {'ECPrivateKey', version, privkey, parameters, pubkey}
                //         [0]            [1]       [2]      [3]          [4]
                if let Repr::Tuple(ref mut fields) = ec_key.0
                    && fields.len() >= 4
                {
                    fields[3] = curve_term;
                }
            }
        }

        return Ok(ec_key);
    }

    // Unknown / unsupported algorithm: return badarg matching OTP's behaviour.
    Err(bad())
}

/// `der_decode('Certificate', Der)` -> `{'OTPCertificate', TBS, SigAlg, Sig}`
///
/// OTP reference: `'OTP-PKIX':decode('OTPCertificate', Der)`.
fn decode_cert(der: &[u8]) -> Result<Term, Exception> {
    let (_, cert) = X509Certificate::from_der(der)
        .map_err(|_| Exception::error(Term::atom(atom_badarg().clone())))?;

    let tbs = &cert.tbs_certificate;

    let version_str = match tbs.version {
        X509Version::V1 => "v1",
        X509Version::V2 => "v2",
        X509Version::V3 => "v3",
        _ => "v3",
    };

    let serial = biguint_to_int(&BigUint::from_bytes_be(tbs.raw_serial()));

    let tbs_term = record(
        "OTPTBSCertificate",
        vec![
            Term::atom(Atom::from_utf8(version_str.as_bytes()).expect("ascii")),
            serial,
            sig_alg(&tbs.signature.algorithm),
            dn(tbs.issuer()),
            validity(&tbs.validity),
            dn(tbs.subject()),
            spki_term(&tbs.subject_pki),
            Term::atom(atom_novalue().clone()), // issuerUniqueID
            Term::atom(atom_novalue().clone()), // subjectUniqueID
            extensions(tbs.extensions()),
        ],
    );

    let sig_algorithm = sig_alg(&cert.signature_algorithm.algorithm);
    let sig = Term(Repr::Binary(cert.signature_value.data.as_ref().to_vec()));

    Ok(record("OTPCertificate", vec![tbs_term, sig_algorithm, sig]))
}

// ---------------------------------------------------------------------------
// X.509 record builders (used by decode_cert)
// ---------------------------------------------------------------------------

/// Convert raw OID bytes (BER sub-identifiers, no tag/length) to an OTP integer tuple.
fn oid_bytes_to_term(bytes: &[u8]) -> Term {
    let mut arcs: Vec<u64> = Vec::new();
    if bytes.is_empty() {
        return Term(Repr::Tuple(vec![]));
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
    Term(Repr::Tuple(
        arcs.iter().map(|&n| Term(Repr::Int(n as i64))).collect(),
    ))
}

fn oid_term(oid: &asn1_rs::Oid<'_>) -> Term {
    oid_bytes_to_term(oid.as_bytes())
}

fn sig_alg(oid: &asn1_rs::Oid<'_>) -> Term {
    record(
        "SignatureAlgorithm",
        vec![oid_term(oid), Term::atom(atom_novalue().clone())],
    )
}

fn dn(name: &X509Name<'_>) -> Term {
    let rdns: Vec<Term> = name
        .iter()
        .map(|rdn| {
            let atavs: Vec<Term> = rdn
                .iter()
                .map(|atav| {
                    let oid = oid_term(atav.attr_type()); // attr_type() -> &Oid
                    let val = match atav.attr_value().as_str() {
                        Ok(s) => Term(Repr::Binary(s.as_bytes().to_vec())),
                        Err(_) => Term(Repr::Binary(atav.attr_value().data.to_vec())),
                    };
                    record("AttributeTypeAndValue", vec![oid, val])
                })
                .collect();
            t_list(atavs)
        })
        .collect();
    Term(Repr::Tuple(vec![
        Term::atom(Atom::from_utf8(b"rdnSequence").expect("ascii")),
        t_list(rdns),
    ]))
}

fn validity(v: &Validity) -> Term {
    fn time_term(t: &ASN1Time) -> Term {
        let ts = format!("{}", t.timestamp()).into_bytes();
        Term(Repr::Tuple(vec![
            Term::atom(Atom::from_utf8(b"generalTime").expect("ascii")),
            Term(Repr::Binary(ts)),
        ]))
    }
    record(
        "Validity",
        vec![time_term(&v.not_before), time_term(&v.not_after)],
    )
}

fn spki_term(spki: &SubjectPublicKeyInfo<'_>) -> Term {
    let alg = sig_alg(&spki.algorithm.algorithm);
    let key = Term(Repr::Binary(spki.subject_public_key.data.as_ref().to_vec()));
    record("OTPSubjectPublicKeyInfo", vec![alg, key])
}

fn extensions(exts: &[X509Extension<'_>]) -> Term {
    let v: Vec<Term> = exts
        .iter()
        .map(|ext| {
            let oid = oid_term(&ext.oid);
            let crit = if ext.critical {
                Term::atom(atom_true().clone())
            } else {
                Term::atom(atom_false_a().clone())
            };
            let val = Term(Repr::Binary(ext.value.to_vec()));
            record("Extension", vec![oid, crit, val])
        })
        .collect();
    t_list(v)
}

// ---------------------------------------------------------------------------
// Minimal DER helpers for ECPrivateKey (SEC1) parsing
// ---------------------------------------------------------------------------

struct DerErr;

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

// ---------------------------------------------------------------------------
// BIF: public_key:der_decode/2 (#pk-2)
// ---------------------------------------------------------------------------

/// `public_key:der_decode(Asn1Type, DerBin) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:der_decode/2`.
#[bif(module = "public_key", name = "der_decode", arity = 2, cost = 50)]
pub fn bif_der_decode_2(asn1_type: Term, der_bin: Term) -> Result<Term, Exception> {
    let type_str = match &asn1_type.0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    let der = match &der_bin.0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match type_str.as_str() {
        "Certificate" | "OTPCertificate" => decode_cert(&der),
        "RSAPublicKey" => decode_rsa_pub_key(&der),
        "RSAPrivateKey" => decode_rsa_priv_key(&der),
        "SubjectPublicKeyInfo" => decode_spki(&der),
        "ECPrivateKey" => decode_ec_priv_key(&der),
        "PrivateKeyInfo" => decode_private_key_info(&der),
        _ => Err(Exception::error(Term(Repr::Tuple(vec![
            Term::atom(atom_badarg().clone()),
            Term(Repr::Tuple(vec![
                Term::atom(Atom::from_utf8(b"unknown_type").expect("ascii")),
                asn1_type.clone(),
            ])),
        ])))),
    }
}

// ---------------------------------------------------------------------------
// BIF: public_key:pem_entry_decode/1,2 (#pk-1/#pk-2)
// ---------------------------------------------------------------------------

/// `public_key:pem_entry_decode({Tag, DerBin, not_encrypted}) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_decode/1`.
#[bif(module = "public_key", name = "pem_entry_decode", arity = 1, cost = 50)]
pub fn bif_pem_entry_decode_1(pem_entry: Term) -> Result<Term, Exception> {
    bif_pem_entry_decode_2_inner(pem_entry, Term(Repr::Nil))
}

/// `public_key:pem_entry_decode({Tag, DerBin, not_encrypted}, Password) -> term()`
///
/// OTP source: `lib/public_key/src/public_key.erl:pem_entry_decode/2`.
#[bif(module = "public_key", name = "pem_entry_decode", arity = 2, cost = 50)]
pub fn bif_pem_entry_decode_2(pem_entry: Term, _password: Term) -> Result<Term, Exception> {
    let fields = match &pem_entry.0 {
        Repr::Tuple(f) if f.len() == 3 => f.clone(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let tag_str = match &fields[0].0 {
        Repr::Atom(a) => a.atom().as_str().to_string(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    let der = match &fields[1].0 {
        Repr::Binary(b) => b.clone(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    // Only not_encrypted entries handled in this BIF.
    let not_enc = match &fields[2].0 {
        Repr::Atom(a) => a.atom().as_str() == "not_encrypted",
        _ => false,
    };
    if !not_enc {
        return Err(Exception::error(Term::atom(atom_badarg().clone())));
    }

    match tag_str.as_str() {
        "Certificate" | "OTPCertificate" => decode_cert(&der),
        "RSAPublicKey" => decode_rsa_pub_key(&der),
        "RSAPrivateKey" => decode_rsa_priv_key(&der),
        "SubjectPublicKeyInfo" => decode_spki(&der),
        "ECPrivateKey" => decode_ec_priv_key(&der),
        "PrivateKeyInfo" => decode_private_key_info(&der),
        _ => bif_der_decode_2_inner(fields[0].clone(), fields[1].clone()),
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

/// Convert an OTP key record to `(algorithm, crypto_key_list)` for `crypto:verify/5`.
///
/// OTP source: `public_key:format_verify_key/1`.
fn format_verify_key(key: &Term) -> Result<(String, Term), Exception> {
    let fields = match &key.0 {
        Repr::Tuple(f) if !f.is_empty() => f.clone(),
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };

    match &fields[0].0 {
        Repr::Atom(a) => match a.atom().as_str() {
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
        Repr::Tuple(inner) if inner.len() >= 2 => {
            // Outer is a tuple-of-tuples: {#'ECPoint'{}, Curve}
            if matches!(&inner[0].0, Repr::Atom(a) if a.atom().as_str() == "ECPoint") {
                let point = inner[1].clone();
                let curve_term = fields
                    .get(1)
                    .cloned()
                    .unwrap_or(Term::atom(atom_badarg().clone()));
                let curve_atom = ec_curve_atom(&curve_term)?;
                Ok(("ecdsa".to_string(), t_list(vec![point, curve_atom])))
            } else {
                Err(Exception::error(Term::atom(atom_badarg().clone())))
            }
        }
        _ => try_ecdsa_key(key),
    }
}

fn try_ecdsa_key(key: &Term) -> Result<(String, Term), Exception> {
    let fields = match &key.0 {
        Repr::Tuple(f) if f.len() >= 2 => f,
        _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
    };
    // {{'ECPoint', Point}, Curve}
    if let Repr::Tuple(inner) = &fields[0].0
        && inner.len() >= 2
        && let Repr::Atom(a) = &inner[0].0
        && a.atom().as_str() == "ECPoint"
    {
        let point = inner[1].clone();
        let curve_atom = ec_curve_atom(&fields[1])?;
        return Ok(("ecdsa".to_string(), t_list(vec![point, curve_atom])));
    }
    Err(Exception::error(Term::atom(atom_badarg().clone())))
}

/// Extract curve atom from `{'namedCurve', OidTuple}` or a direct atom.
fn ec_curve_atom(curve_param: &Term) -> Result<Term, Exception> {
    match &curve_param.0 {
        Repr::Tuple(fields) if fields.len() == 2 => {
            // {'namedCurve', OidTuple}
            let arcs: Vec<i64> = match &fields[1].0 {
                Repr::Tuple(elems) => elems
                    .iter()
                    .map(|e| match &e.0 {
                        Repr::Int(n) => *n,
                        _ => -1,
                    })
                    .collect(),
                _ => return Err(Exception::error(Term::atom(atom_badarg().clone()))),
            };
            let name = if arcs == [1, 2, 840, 10045, 3, 1, 7] {
                "secp256r1"
            } else if arcs == [1, 3, 132, 0, 34] {
                "secp384r1"
            } else {
                return Err(Exception::error(Term::atom(atom_notsup().clone())));
            };
            Ok(Term::atom(Atom::from_utf8(name.as_bytes()).expect("ascii")))
        }
        Repr::Atom(a) => match a.atom().as_str() {
            "secp256r1" | "prime256v1" | "secp384r1" => Ok(curve_param.clone()),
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

    #[test]
    fn pem_decode_empty_returns_nil() {
        let result = bif_pem_decode_1_inner(Term(Repr::Binary(vec![]))).unwrap();
        assert_eq!(result, Term(Repr::Nil));
    }

    #[test]
    fn pem_decode_non_binary_is_badarg() {
        bif_pem_decode_1_inner(Term::atom(Atom::from_utf8(b"atom").unwrap()))
            .expect_err("must be badarg");
    }

    #[test]
    fn pem_decode_cert_produces_certificate_entry() {
        let pem = test_cert_pem();
        let result = bif_pem_decode_1_inner(Term(Repr::Binary(pem.into_bytes()))).unwrap();
        let Repr::Cons(ref cell) = result.0 else {
            panic!("expected list")
        };
        let (ref entry, ref tail) = **cell;
        assert_eq!(*tail, Term(Repr::Nil));
        let Repr::Tuple(ref f) = entry.0 else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "Certificate"));
        assert!(matches!(&f[1].0, Repr::Binary(_)));
        assert!(matches!(&f[2].0, Repr::Atom(a) if a.atom().as_str() == "not_encrypted"));
    }

    #[test]
    fn der_decode_rsa_pub_key_round_trip() {
        let (pub_der, _) = rsa_key_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"RSAPublicKey").unwrap()),
            Term(Repr::Binary(pub_der)),
        )
        .unwrap();
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 3);
        assert!(matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "RSAPublicKey"));
        assert!(matches!(&f[1].0, Repr::Int(_) | Repr::BigInt(_)));
        assert!(matches!(&f[2].0, Repr::Int(_) | Repr::BigInt(_)));
    }

    #[test]
    fn der_decode_rsa_priv_key_round_trip() {
        // OTP probe (OTP 29.0.1):
        //   public_key:generate_key({rsa, 2048, 65537}),
        //   element(2, Key) -> 'two-prime'  (not integer 0)
        // PKCS-1.asn1: PKCS1-Version ::= INTEGER { two-prime(0), multi(1) }
        // OTP's ASN.1 compiler decodes named-integer value 0 as the atom 'two-prime'.
        let (_, priv_der) = rsa_key_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"RSAPrivateKey").unwrap()),
            Term(Repr::Binary(priv_der)),
        )
        .unwrap();
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple")
        };
        // tag + 10 fields = 11
        assert_eq!(f.len(), 11);
        assert!(matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "RSAPrivateKey"));
        // version: OTP probe shows 'two-prime' atom (PKCS1-Version named integer 0).
        assert!(
            matches!(&f[1].0, Repr::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be atom 'two-prime' (OTP PKCS1-Version named integer), got {:?}",
            f[1]
        );
    }

    #[test]
    fn der_decode_cert_returns_otp_cert_record() {
        let pem = test_cert_pem();
        let der = first_pem_der(pem.as_bytes());
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"Certificate").unwrap()),
            Term(Repr::Binary(der)),
        )
        .unwrap();
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple")
        };
        assert_eq!(f.len(), 4);
        assert!(matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "OTPCertificate"));
    }

    #[test]
    fn der_decode_unknown_type_errors() {
        bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"NoSuchType").unwrap()),
            Term(Repr::Binary(vec![0x30, 0x00])),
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
            Term(Repr::Binary(pub_der)),
        )
        .unwrap();

        let result = bif_pk_verify_4_inner(
            Term(Repr::Binary(msg.to_vec())),
            Term::atom(Atom::from_utf8(b"sha256").unwrap()),
            Term(Repr::Binary(sig)),
            otp_pub,
        )
        .unwrap();

        assert!(
            matches!(&result.0, Repr::Atom(a) if a.atom().as_str() == "true"),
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
            Term(Repr::Binary(pkcs8_der)),
        )
        .unwrap();
        // Must decode to the inner RSAPrivateKey:
        // {'RSAPrivateKey', 'two-prime', N, E, D, P, Q, Exp1, Exp2, Coeff, asn1_NOVALUE}
        // OTP probe (OTP 29.0.1): version field is atom 'two-prime' (PKCS1-Version named integer 0).
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(f.len(), 11, "RSAPrivateKey has tag + 10 fields");
        assert!(
            matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "tag must be RSAPrivateKey"
        );
        assert!(
            matches!(&f[1].0, Repr::Atom(a) if a.atom().as_str() == "two-prime"),
            "version must be atom 'two-prime', got {:?}",
            f[1]
        );
        assert!(
            matches!(&f[2].0, Repr::Int(_) | Repr::BigInt(_)),
            "N must be integer"
        );
        assert!(
            matches!(&f[3].0, Repr::Int(_) | Repr::BigInt(_)),
            "E must be integer"
        );
    }

    #[test]
    fn der_decode_private_key_info_ecdsa_returns_ec_private_key_record() {
        // OTP probe (OTP 29.0.1):
        //   public_key:der_decode('PrivateKeyInfo', Der) for a P-256 PKCS#8 key returns:
        //   {'ECPrivateKey', ecPrivkeyVer1, <<PrivKeyBytes>>,
        //    {namedCurve, {1,2,840,10045,3,1,7}}, <<PubKeyBytes>>, asn1_NOVALUE}
        //   tuple_size = 6 (tag + 5 fields).
        //   OTP record: lib/public_key/include/public_key.hrl ECPrivateKey
        //     {version, privateKey, parameters, publicKey, attributes}.
        let pkcs8_der = ecdsa_p256_pkcs8_der();
        let result = bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term(Repr::Binary(pkcs8_der)),
        )
        .unwrap();
        // {'ECPrivateKey', ecPrivkeyVer1, PrivKey, {namedCurve, OidTuple}, PubKey, asn1_NOVALUE}
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(
            f.len(),
            6,
            "ECPrivateKey 6-tuple: tag + version + privkey + params + pubkey + attributes"
        );
        assert!(
            matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be ECPrivateKey"
        );
        // version: ecPrivkeyVer1 atom (OTP ASN.1: INTEGER { ecPrivkeyVer1(1) })
        assert!(
            matches!(&f[1].0, Repr::Atom(a) if a.atom().as_str() == "ecPrivkeyVer1"),
            "version must be atom ecPrivkeyVer1, got {:?}",
            f[1]
        );
        assert!(
            matches!(&f[2].0, Repr::Binary(_)),
            "private key must be binary"
        );
        // parameters must be {'namedCurve', {1,2,840,10045,3,1,7}} for P-256
        let Repr::Tuple(ref params) = f[3].0 else {
            panic!("parameters must be a tuple, got {:?}", f[3])
        };
        assert_eq!(params.len(), 2, "namedCurve tuple has 2 elements");
        assert!(
            matches!(&params[0].0, Repr::Atom(a) if a.atom().as_str() == "namedCurve"),
            "parameters tag must be namedCurve"
        );
        // P-256 OID: 1.2.840.10045.3.1.7
        let Repr::Tuple(ref arcs) = params[1].0 else {
            panic!("OID must be a tuple")
        };
        let arc_vals: Vec<i64> = arcs
            .iter()
            .map(|t| match &t.0 {
                Repr::Int(n) => *n,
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
            matches!(&f[4].0, Repr::Binary(_) | Repr::Atom(_)),
            "publicKey must be binary or asn1_NOVALUE, got {:?}",
            f[4]
        );
        // attributes = asn1_NOVALUE
        assert!(
            matches!(&f[5].0, Repr::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "attributes must be asn1_NOVALUE, got {:?}",
            f[5]
        );
    }

    #[test]
    fn der_decode_ec_private_key_sec1_has_otp_shape() {
        // OTP probe (OTP 29.0.1):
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
            Term(Repr::Binary(sec1_der)),
        )
        .unwrap();
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple, got {:?}", result)
        };
        assert_eq!(f.len(), 6, "ECPrivateKey 6-tuple: tag + 5 fields");
        assert!(
            matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "ECPrivateKey"),
            "tag must be ECPrivateKey"
        );
        assert!(
            matches!(&f[1].0, Repr::Atom(a) if a.atom().as_str() == "ecPrivkeyVer1"),
            "version must be atom ecPrivkeyVer1 (not integer 1), got {:?}",
            f[1]
        );
        assert!(
            matches!(&f[5].0, Repr::Atom(a) if a.atom().as_str() == "asn1_NOVALUE"),
            "attributes (field 5) must be asn1_NOVALUE, got {:?}",
            f[5]
        );
    }

    #[test]
    fn pem_entry_decode_private_key_info_rsa_round_trips() {
        let pkcs8_der = rsa_pkcs8_der();
        let entry = Term(Repr::Tuple(vec![
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term(Repr::Binary(pkcs8_der)),
            Term::atom(Atom::from_utf8(b"not_encrypted").unwrap()),
        ]));
        let result = bif_pem_entry_decode_1_inner(entry).unwrap();
        let Repr::Tuple(ref f) = result.0 else {
            panic!("expected tuple")
        };
        assert!(
            matches!(&f[0].0, Repr::Atom(a) if a.atom().as_str() == "RSAPrivateKey"),
            "pem_entry_decode of PrivateKeyInfo RSA must yield RSAPrivateKey record"
        );
    }

    #[test]
    fn der_decode_private_key_info_malformed_is_badarg() {
        bif_der_decode_2_inner(
            Term::atom(Atom::from_utf8(b"PrivateKeyInfo").unwrap()),
            Term(Repr::Binary(vec![0x30, 0x03, 0x02, 0x01, 0x00])),
        )
        .expect_err("malformed PKCS#8 must return badarg");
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
}
