//! Selected typed X.509 walker and host ETF certificate renderer.
//!
//! OTP `public_key.beam` owns `der_decode/2` and `der_encode/2`. This module
//! only prepares the deep `OTPCertificate` argument for SSL verify callbacks.

use erly_etf::{BigInt as EtfBigInt, Sign as EtfSign, Term as EtfTerm};
use erly_symbols::Atom;
use num_bigint::{BigInt, BigUint, Sign};
use rsa::traits::PublicKeyParts;
use x509_parser::prelude::*;
use x509_parser::public_key::PublicKey;

use crate::certificate_result::{
    AccessDescription, AlgorithmIdentifierResult, AlgorithmParameters, Asn1StringKind,
    AttributeTypeAndValueResult, AttributeValue, CertificateExtensionResult,
    CertificateExtensionValue, CertificateProfile, CertificatePublicKey, CertificateResult,
    CertificateValidity, CertificateVersion, DistinguishedName, GeneralName, KeyUsageFlag, Oid,
    PolicyInformation, PolicyQualifier, PublicKeyAlgorithmResult, PublicKeyParameters,
    SubjectPublicKeyInfoResult, TbsCertificateResult, TimeKind, TimeValue,
};
use crate::der::{
    DerErr, DerTlv, der_bit_str, der_int, der_oct_str, der_oid_bytes, der_seq, der_tlv,
};

#[derive(Clone, Copy, Debug)]
pub struct CertificateDecodeError;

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

fn decode_certificate_result(
    der: &[u8],
    profile: CertificateProfile,
) -> Result<CertificateResult, CertificateDecodeError> {
    let bad = || CertificateDecodeError;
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
        .map(Ok::<SubjectPublicKeyInfoResult, CertificateDecodeError>)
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

fn atom(name: &'static str) -> EtfTerm {
    EtfTerm::Atom(Atom::known(name))
}

fn tuple(values: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    EtfTerm::Tuple(values.into_iter().collect())
}

fn record(name: &'static str, fields: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    tuple(std::iter::once(atom(name)).chain(fields))
}

fn list(values: impl IntoIterator<Item = EtfTerm>) -> EtfTerm {
    let elements: Vec<_> = values.into_iter().collect();
    if elements.is_empty() {
        EtfTerm::Nil
    } else {
        EtfTerm::List {
            elements,
            tail: Box::new(EtfTerm::Nil),
        }
    }
}

fn charlist(bytes: &[u8]) -> EtfTerm {
    list(bytes.iter().copied().map(EtfTerm::SmallInteger))
}

fn integer(value: &BigInt) -> EtfTerm {
    if let Ok(number) = i64::try_from(value.clone()) {
        if (0..=255).contains(&number) {
            return EtfTerm::SmallInteger(number as u8);
        }
        if let Ok(number) = i32::try_from(number) {
            return EtfTerm::Integer(number);
        }
    }
    let (sign, digits) = value.to_bytes_le();
    EtfTerm::BigInt(EtfBigInt {
        sign: if sign == Sign::Minus {
            EtfSign::Negative
        } else {
            EtfSign::Positive
        },
        digits,
    })
}

fn optional_binary(value: &Option<Vec<u8>>) -> EtfTerm {
    value.as_ref().map_or_else(
        || atom("asn1_NOVALUE"),
        |bytes| EtfTerm::Binary(bytes.clone()),
    )
}

fn optional_integer(value: &Option<BigInt>) -> EtfTerm {
    value.as_ref().map_or_else(|| atom("asn1_NOVALUE"), integer)
}

fn oid_etf(value: &Oid) -> EtfTerm {
    tuple(value.0.iter().map(|arc| integer(&BigInt::from(*arc))))
}

fn algorithm_etf(value: &AlgorithmIdentifierResult, tag: &'static str) -> EtfTerm {
    let parameters = match &value.parameters {
        AlgorithmParameters::Absent => atom("asn1_NOVALUE"),
        AlgorithmParameters::OpenType(bytes) => {
            record("asn1_OPENTYPE", [EtfTerm::Binary(bytes.clone())])
        }
    };
    record(tag, [oid_etf(&value.oid), parameters])
}

fn attribute_value_etf(value: &AttributeValue) -> EtfTerm {
    match value {
        AttributeValue::BareCharlist(bytes) => charlist(bytes),
        AttributeValue::Utf8Binary(bytes) => {
            tuple([atom("utf8String"), EtfTerm::Binary(bytes.clone())])
        }
        AttributeValue::NamedCharlist(kind, bytes) => {
            let name = match kind {
                Asn1StringKind::Printable => "printableString",
                Asn1StringKind::Teletex => "teletexString",
                Asn1StringKind::Ia5 => "ia5String",
                Asn1StringKind::Bmp => "bmpString",
                Asn1StringKind::Numeric => "numericString",
                Asn1StringKind::General => "generalString",
                Asn1StringKind::Videotex => "videotexString",
                Asn1StringKind::Universal => "universalString",
            };
            tuple([atom(name), charlist(bytes)])
        }
        AttributeValue::RawBinary(bytes) => EtfTerm::Binary(bytes.clone()),
    }
}

fn distinguished_name_etf(value: &DistinguishedName) -> EtfTerm {
    let rdns = value.rdns.iter().map(|rdn| {
        list(rdn.iter().map(|atav| {
            record(
                "AttributeTypeAndValue",
                [oid_etf(&atav.oid), attribute_value_etf(&atav.value)],
            )
        }))
    });
    tuple([atom("rdnSequence"), list(rdns)])
}

fn validity_etf(value: &CertificateValidity) -> EtfTerm {
    let time = |value: &TimeValue| {
        tuple([
            atom(match value.kind {
                TimeKind::Utc => "utcTime",
                TimeKind::General => "generalTime",
            }),
            charlist(&value.bytes),
        ])
    };
    record(
        "Validity",
        [time(&value.not_before), time(&value.not_after)],
    )
}

fn public_key_parameters_etf(value: &PublicKeyParameters) -> EtfTerm {
    match value {
        PublicKeyParameters::Absent => atom("asn1_NOVALUE"),
        PublicKeyParameters::Null => atom("NULL"),
        PublicKeyParameters::NamedCurve(oid) => tuple([atom("namedCurve"), oid_etf(oid)]),
    }
}

fn spki_etf(value: &SubjectPublicKeyInfoResult) -> EtfTerm {
    match value {
        SubjectPublicKeyInfoResult::Bare {
            algorithm,
            key_bits,
        } => record(
            "SubjectPublicKeyInfo",
            [
                algorithm_etf(algorithm, "AlgorithmIdentifier"),
                EtfTerm::Binary(key_bits.clone()),
            ],
        ),
        SubjectPublicKeyInfoResult::Deep { algorithm, key } => {
            let algorithm = record(
                "PublicKeyAlgorithm",
                [
                    oid_etf(&algorithm.oid),
                    public_key_parameters_etf(&algorithm.parameters),
                ],
            );
            let key = match key {
                CertificatePublicKey::Rsa {
                    modulus,
                    public_exponent,
                } => record("RSAPublicKey", [integer(modulus), integer(public_exponent)]),
                CertificatePublicKey::EcPoint(bytes) => {
                    record("ECPoint", [EtfTerm::Binary(bytes.clone())])
                }
            };
            record("OTPSubjectPublicKeyInfo", [algorithm, key])
        }
    }
}

fn general_name_etf(value: &GeneralName) -> EtfTerm {
    let (tag, value) = match value {
        GeneralName::Rfc822(bytes) => ("rfc822Name", charlist(bytes)),
        GeneralName::Dns(bytes) => ("dNSName", charlist(bytes)),
        GeneralName::Uri(bytes) => ("uniformResourceIdentifier", charlist(bytes)),
        GeneralName::Ip(bytes) => ("iPAddress", EtfTerm::Binary(bytes.clone())),
        GeneralName::RegisteredId(oid) => ("registeredID", oid_etf(oid)),
        GeneralName::DirectoryName(name) => ("directoryName", distinguished_name_etf(name)),
    };
    tuple([atom(tag), value])
}

fn key_usage_atom(flag: KeyUsageFlag) -> EtfTerm {
    atom(match flag {
        KeyUsageFlag::DigitalSignature => "digitalSignature",
        KeyUsageFlag::NonRepudiation => "nonRepudiation",
        KeyUsageFlag::KeyEncipherment => "keyEncipherment",
        KeyUsageFlag::DataEncipherment => "dataEncipherment",
        KeyUsageFlag::KeyAgreement => "keyAgreement",
        KeyUsageFlag::KeyCertSign => "keyCertSign",
        KeyUsageFlag::CrlSign => "cRLSign",
        KeyUsageFlag::EncipherOnly => "encipherOnly",
        KeyUsageFlag::DecipherOnly => "decipherOnly",
    })
}

fn extension_value_etf(value: &CertificateExtensionValue) -> EtfTerm {
    match value {
        CertificateExtensionValue::Raw(bytes)
        | CertificateExtensionValue::SubjectKeyIdentifier(bytes) => EtfTerm::Binary(bytes.clone()),
        CertificateExtensionValue::KeyUsage(flags) => {
            list(flags.iter().copied().map(key_usage_atom))
        }
        CertificateExtensionValue::BasicConstraints { ca, path_len } => record(
            "BasicConstraints",
            [
                atom(if *ca { "true" } else { "false" }),
                optional_integer(path_len),
            ],
        ),
        CertificateExtensionValue::ExtendedKeyUsage(oids) => list(oids.iter().map(oid_etf)),
        CertificateExtensionValue::SubjectAltName(names) => {
            list(names.iter().map(general_name_etf))
        }
        CertificateExtensionValue::AuthorityKeyIdentifier {
            key_identifier,
            issuer,
            serial,
        } => record(
            "AuthorityKeyIdentifier",
            [
                optional_binary(key_identifier),
                issuer.as_ref().map_or_else(
                    || atom("asn1_NOVALUE"),
                    |names| list(names.iter().map(general_name_etf)),
                ),
                optional_integer(serial),
            ],
        ),
        CertificateExtensionValue::CertificatePolicies(policies) => {
            list(policies.iter().map(|policy| {
                let qualifiers = policy.qualifiers.as_ref().map_or_else(
                    || atom("asn1_NOVALUE"),
                    |qualifiers| {
                        list(qualifiers.iter().map(|qualifier| {
                            record(
                                "PolicyQualifierInfo",
                                [oid_etf(&qualifier.oid), charlist(&qualifier.uri)],
                            )
                        }))
                    },
                );
                record("PolicyInformation", [oid_etf(&policy.oid), qualifiers])
            }))
        }
        CertificateExtensionValue::AuthorityInfoAccess(descriptions) => {
            list(descriptions.iter().map(|description| {
                record(
                    "AccessDescription",
                    [
                        oid_etf(&description.method),
                        general_name_etf(&description.location),
                    ],
                )
            }))
        }
    }
}

fn extension_etf(value: &CertificateExtensionResult) -> EtfTerm {
    record(
        "Extension",
        [
            oid_etf(&value.oid),
            atom(if value.critical { "true" } else { "false" }),
            extension_value_etf(&value.value),
        ],
    )
}

fn certificate_etf(value: &CertificateResult) -> EtfTerm {
    let profile = value.profile;
    let (certificate_tag, tbs_tag, tbs_signature_tag, outer_signature_tag) = match profile {
        CertificateProfile::Plain => (
            "Certificate",
            "TBSCertificate",
            "TBSCertificate_signature",
            "Certificate_algorithmIdentifier",
        ),
        CertificateProfile::OtpBare => (
            "OTPCertificate",
            "OTPTBSCertificate",
            "OTPTBSCertificate_signature",
            "OTPCertificate_signatureAlgorithm",
        ),
        CertificateProfile::OtpDeep => (
            "OTPCertificate",
            "OTPTBSCertificate",
            "SignatureAlgorithm",
            "SignatureAlgorithm",
        ),
    };
    let version = atom(match value.tbs.version {
        CertificateVersion::V1 => "v1",
        CertificateVersion::V2 => "v2",
        CertificateVersion::V3 => "v3",
    });
    let extensions = value.tbs.extensions.as_ref().map_or_else(
        || atom("asn1_NOVALUE"),
        |extensions| list(extensions.iter().map(extension_etf)),
    );
    let tbs = record(
        tbs_tag,
        [
            version,
            integer(&value.tbs.serial),
            algorithm_etf(&value.tbs.signature, tbs_signature_tag),
            distinguished_name_etf(&value.tbs.issuer),
            validity_etf(&value.tbs.validity),
            distinguished_name_etf(&value.tbs.subject),
            spki_etf(&value.tbs.subject_public_key_info),
            optional_binary(&value.tbs.issuer_unique_id),
            optional_binary(&value.tbs.subject_unique_id),
            extensions,
        ],
    );
    record(
        certificate_tag,
        [
            tbs,
            algorithm_etf(&value.signature_algorithm, outer_signature_tag),
            EtfTerm::Binary(value.signature.clone()),
        ],
    )
}

/// Decode the deep OTP certificate callback value without building a VM term.
///
/// The returned ETF tree is host owned and may cross the SSL worker boundary.
pub fn decode_otp_certificate_deep_etf(der: &[u8]) -> Result<EtfTerm, CertificateDecodeError> {
    decode_certificate_result(der, CertificateProfile::OtpDeep).map(|cert| certificate_etf(&cert))
}
