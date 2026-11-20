//! Typed host results for OTP-compatible X.509 certificate decoding.
//!
//! The DER walker owns every certificate-specific semantic decision. Renderers
//! translate this closed schema to one destination-scoped canonical build plan.

use num_bigint::BigInt;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CertificateResult {
    pub(crate) tbs: TbsCertificateResult,
    pub(crate) signature_algorithm: AlgorithmIdentifierResult,
    pub(crate) signature: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TbsCertificateResult {
    pub(crate) version: CertificateVersion,
    pub(crate) serial: BigInt,
    pub(crate) signature: AlgorithmIdentifierResult,
    pub(crate) issuer: DistinguishedName,
    pub(crate) validity: CertificateValidity,
    pub(crate) subject: DistinguishedName,
    pub(crate) subject_public_key_info: SubjectPublicKeyInfoResult,
    pub(crate) issuer_unique_id: Option<Vec<u8>>,
    pub(crate) subject_unique_id: Option<Vec<u8>>,
    pub(crate) extensions: Option<Vec<CertificateExtensionResult>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CertificateVersion {
    V1,
    V2,
    V3,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Oid(pub(crate) Vec<i64>);

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AlgorithmIdentifierResult {
    pub(crate) oid: Oid,
    pub(crate) parameters: AlgorithmParameters,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AlgorithmParameters {
    Absent,
    OpenType(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DistinguishedName {
    pub(crate) rdns: Vec<Vec<AttributeTypeAndValueResult>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AttributeTypeAndValueResult {
    pub(crate) oid: Oid,
    pub(crate) value: AttributeValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AttributeValue {
    BareCharlist(Vec<u8>),
    Utf8Binary(Vec<u8>),
    NamedCharlist(Asn1StringKind, Vec<u8>),
    RawBinary(Vec<u8>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Asn1StringKind {
    Printable,
    Teletex,
    Ia5,
    Bmp,
    Numeric,
    General,
    Videotex,
    Universal,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CertificateValidity {
    pub(crate) not_before: TimeValue,
    pub(crate) not_after: TimeValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TimeValue {
    pub(crate) kind: TimeKind,
    pub(crate) bytes: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TimeKind {
    Utc,
    General,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum SubjectPublicKeyInfoResult {
    Bare {
        algorithm: AlgorithmIdentifierResult,
        key_bits: Vec<u8>,
    },
    Deep {
        algorithm: PublicKeyAlgorithmResult,
        key: CertificatePublicKey,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublicKeyAlgorithmResult {
    pub(crate) oid: Oid,
    pub(crate) parameters: PublicKeyParameters,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PublicKeyParameters {
    Absent,
    Null,
    NamedCurve(Oid),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CertificatePublicKey {
    Rsa {
        modulus: BigInt,
        public_exponent: BigInt,
    },
    EcPoint(Vec<u8>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CertificateExtensionResult {
    pub(crate) oid: Oid,
    pub(crate) critical: bool,
    pub(crate) value: CertificateExtensionValue,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum CertificateExtensionValue {
    Raw(Vec<u8>),
    KeyUsage(Vec<KeyUsageFlag>),
    BasicConstraints {
        ca: bool,
        path_len: Option<BigInt>,
    },
    ExtendedKeyUsage(Vec<Oid>),
    SubjectAltName(Vec<GeneralName>),
    SubjectKeyIdentifier(Vec<u8>),
    AuthorityKeyIdentifier {
        key_identifier: Option<Vec<u8>>,
        issuer: Option<Vec<GeneralName>>,
        serial: Option<BigInt>,
    },
    CertificatePolicies(Vec<PolicyInformation>),
    AuthorityInfoAccess(Vec<AccessDescription>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyUsageFlag {
    DigitalSignature,
    NonRepudiation,
    KeyEncipherment,
    DataEncipherment,
    KeyAgreement,
    KeyCertSign,
    CrlSign,
    EncipherOnly,
    DecipherOnly,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GeneralName {
    Rfc822(Vec<u8>),
    Dns(Vec<u8>),
    Uri(Vec<u8>),
    Ip(Vec<u8>),
    RegisteredId(Oid),
    DirectoryName(DistinguishedName),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PolicyInformation {
    pub(crate) oid: Oid,
    pub(crate) qualifiers: Option<Vec<PolicyQualifier>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PolicyQualifier {
    pub(crate) oid: Oid,
    pub(crate) uri: Vec<u8>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AccessDescription {
    pub(crate) method: Oid,
    pub(crate) location: GeneralName,
}
