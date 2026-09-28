//! Typed host results for OTP-compatible X.509 certificate decoding.
//!
//! The DER walker owns every certificate-specific semantic decision. Renderers
//! only translate this closed schema to the legacy `Term` surface or, under the
//! selected term-heap boundary, to one destination-scoped build plan.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
use erly_symbols::Atom;
use num_bigint::BigInt;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BuiltTerm, OwnedBinaryBytes, RegionSetTermBuildRejection, TermBuilder};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CertificateProfile {
    Plain,
    OtpBare,
    OtpDeep,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CombinedCertificateResult {
    pub(crate) der: Vec<u8>,
    pub(crate) certificate: CertificateResult,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CertificateResult {
    pub(crate) profile: CertificateProfile,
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn atom(name: &'static str) -> Term {
    Term::atom(Atom::from_utf8(name.as_bytes()).expect("static atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn record(name: &'static str, fields: Vec<Term>) -> Term {
    let mut values = Vec::with_capacity(fields.len() + 1);
    values.push(atom(name));
    values.extend(fields);
    Term::tuple(values)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn list(values: impl IntoIterator<Item = Term>) -> Term {
    let values: Vec<_> = values.into_iter().collect();
    values
        .into_iter()
        .rev()
        .fold(Term::nil(), |tail, head| Term::cons(head, tail))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn charlist(bytes: &[u8]) -> Term {
    list(bytes.iter().map(|byte| Term::int(i64::from(*byte))))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn optional_binary(bytes: &Option<Vec<u8>>) -> Term {
    bytes
        .as_ref()
        .map_or_else(|| atom("asn1_NOVALUE"), |bytes| Term::binary(bytes.clone()))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn optional_integer(value: &Option<BigInt>) -> Term {
    value
        .as_ref()
        .map_or_else(|| atom("asn1_NOVALUE"), integer_term)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn integer_term(value: &BigInt) -> Term {
    i64::try_from(value.clone())
        .map(Term::int)
        .unwrap_or_else(|_| Term::bigint(value.clone()))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl Oid {
    pub(crate) fn to_term(&self) -> Term {
        Term::tuple(self.0.iter().copied().map(Term::int).collect())
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl AlgorithmIdentifierResult {
    fn to_term(&self, tag: &'static str) -> Term {
        let parameters = match &self.parameters {
            AlgorithmParameters::Absent => atom("asn1_NOVALUE"),
            AlgorithmParameters::OpenType(bytes) => {
                record("asn1_OPENTYPE", vec![Term::binary(bytes.clone())])
            }
        };
        record(tag, vec![self.oid.to_term(), parameters])
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl AttributeValue {
    fn to_term(&self) -> Term {
        match self {
            Self::BareCharlist(bytes) => charlist(bytes),
            Self::Utf8Binary(bytes) => {
                Term::tuple(vec![atom("utf8String"), Term::binary(bytes.clone())])
            }
            Self::NamedCharlist(kind, bytes) => {
                Term::tuple(vec![atom(kind.atom_name()), charlist(bytes)])
            }
            Self::RawBinary(bytes) => Term::binary(bytes.clone()),
        }
    }
}

impl Asn1StringKind {
    fn atom_name(self) -> &'static str {
        match self {
            Self::Printable => "printableString",
            Self::Teletex => "teletexString",
            Self::Ia5 => "ia5String",
            Self::Bmp => "bmpString",
            Self::Numeric => "numericString",
            Self::General => "generalString",
            Self::Videotex => "videotexString",
            Self::Universal => "universalString",
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl DistinguishedName {
    pub(crate) fn to_term(&self) -> Term {
        let rdns = self.rdns.iter().map(|rdn| {
            list(rdn.iter().map(|atav| {
                record(
                    "AttributeTypeAndValue",
                    vec![atav.oid.to_term(), atav.value.to_term()],
                )
            }))
        });
        Term::tuple(vec![atom("rdnSequence"), list(rdns)])
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl TimeValue {
    fn to_term(&self) -> Term {
        let kind = match self.kind {
            TimeKind::Utc => "utcTime",
            TimeKind::General => "generalTime",
        };
        Term::tuple(vec![atom(kind), charlist(&self.bytes)])
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CertificateValidity {
    fn to_term(&self) -> Term {
        record(
            "Validity",
            vec![self.not_before.to_term(), self.not_after.to_term()],
        )
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl PublicKeyParameters {
    fn to_term(&self) -> Term {
        match self {
            Self::Absent => atom("asn1_NOVALUE"),
            Self::Null => atom("NULL"),
            Self::NamedCurve(oid) => Term::tuple(vec![atom("namedCurve"), oid.to_term()]),
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl SubjectPublicKeyInfoResult {
    fn to_term(&self) -> Term {
        match self {
            Self::Bare {
                algorithm,
                key_bits,
            } => record(
                "SubjectPublicKeyInfo",
                vec![
                    algorithm.to_term("AlgorithmIdentifier"),
                    Term::binary(key_bits.clone()),
                ],
            ),
            Self::Deep { algorithm, key } => {
                let algorithm = record(
                    "PublicKeyAlgorithm",
                    vec![algorithm.oid.to_term(), algorithm.parameters.to_term()],
                );
                let key = match key {
                    CertificatePublicKey::Rsa {
                        modulus,
                        public_exponent,
                    } => record(
                        "RSAPublicKey",
                        vec![integer_term(modulus), integer_term(public_exponent)],
                    ),
                    CertificatePublicKey::EcPoint(bytes) => {
                        record("ECPoint", vec![Term::binary(bytes.clone())])
                    }
                };
                record("OTPSubjectPublicKeyInfo", vec![algorithm, key])
            }
        }
    }
}

impl KeyUsageFlag {
    fn atom_name(self) -> &'static str {
        match self {
            Self::DigitalSignature => "digitalSignature",
            Self::NonRepudiation => "nonRepudiation",
            Self::KeyEncipherment => "keyEncipherment",
            Self::DataEncipherment => "dataEncipherment",
            Self::KeyAgreement => "keyAgreement",
            Self::KeyCertSign => "keyCertSign",
            Self::CrlSign => "cRLSign",
            Self::EncipherOnly => "encipherOnly",
            Self::DecipherOnly => "decipherOnly",
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl GeneralName {
    fn to_term(&self) -> Term {
        let (tag, value) = match self {
            Self::Rfc822(bytes) => ("rfc822Name", charlist(bytes)),
            Self::Dns(bytes) => ("dNSName", charlist(bytes)),
            Self::Uri(bytes) => ("uniformResourceIdentifier", charlist(bytes)),
            Self::Ip(bytes) => ("iPAddress", Term::binary(bytes.clone())),
            Self::RegisteredId(oid) => ("registeredID", oid.to_term()),
            Self::DirectoryName(name) => ("directoryName", name.to_term()),
        };
        Term::tuple(vec![atom(tag), value])
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CertificateExtensionValue {
    pub(crate) fn to_term(&self) -> Term {
        match self {
            Self::Raw(bytes) | Self::SubjectKeyIdentifier(bytes) => Term::binary(bytes.clone()),
            Self::KeyUsage(flags) => list(flags.iter().map(|flag| atom(flag.atom_name()))),
            Self::BasicConstraints { ca, path_len } => record(
                "BasicConstraints",
                vec![
                    atom(if *ca { "true" } else { "false" }),
                    optional_integer(path_len),
                ],
            ),
            Self::ExtendedKeyUsage(oids) => list(oids.iter().map(Oid::to_term)),
            Self::SubjectAltName(names) => list(names.iter().map(GeneralName::to_term)),
            Self::AuthorityKeyIdentifier {
                key_identifier,
                issuer,
                serial,
            } => record(
                "AuthorityKeyIdentifier",
                vec![
                    optional_binary(key_identifier),
                    issuer.as_ref().map_or_else(
                        || atom("asn1_NOVALUE"),
                        |names| list(names.iter().map(GeneralName::to_term)),
                    ),
                    optional_integer(serial),
                ],
            ),
            Self::CertificatePolicies(policies) => list(policies.iter().map(|policy| {
                let qualifiers = policy.qualifiers.as_ref().map_or_else(
                    || atom("asn1_NOVALUE"),
                    |qualifiers| {
                        list(qualifiers.iter().map(|qualifier| {
                            record(
                                "PolicyQualifierInfo",
                                vec![qualifier.oid.to_term(), charlist(&qualifier.uri)],
                            )
                        }))
                    },
                );
                record("PolicyInformation", vec![policy.oid.to_term(), qualifiers])
            })),
            Self::AuthorityInfoAccess(descriptions) => {
                list(descriptions.iter().map(|description| {
                    record(
                        "AccessDescription",
                        vec![description.method.to_term(), description.location.to_term()],
                    )
                }))
            }
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CertificateExtensionResult {
    fn to_term(&self) -> Term {
        record(
            "Extension",
            vec![
                self.oid.to_term(),
                atom(if self.critical { "true" } else { "false" }),
                self.value.to_term(),
            ],
        )
    }
}

impl CertificateProfile {
    fn certificate_tag(self) -> &'static str {
        match self {
            Self::Plain => "Certificate",
            Self::OtpBare | Self::OtpDeep => "OTPCertificate",
        }
    }

    fn tbs_tag(self) -> &'static str {
        match self {
            Self::Plain => "TBSCertificate",
            Self::OtpBare | Self::OtpDeep => "OTPTBSCertificate",
        }
    }

    fn tbs_signature_tag(self) -> &'static str {
        match self {
            Self::Plain => "TBSCertificate_signature",
            Self::OtpBare => "OTPTBSCertificate_signature",
            Self::OtpDeep => "SignatureAlgorithm",
        }
    }

    fn outer_signature_tag(self) -> &'static str {
        match self {
            Self::Plain => "Certificate_algorithmIdentifier",
            Self::OtpBare => "OTPCertificate_signatureAlgorithm",
            Self::OtpDeep => "SignatureAlgorithm",
        }
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CertificateResult {
    pub(crate) fn to_term(&self) -> Term {
        let version = match self.tbs.version {
            CertificateVersion::V1 => "v1",
            CertificateVersion::V2 => "v2",
            CertificateVersion::V3 => "v3",
        };
        let extensions = self.tbs.extensions.as_ref().map_or_else(
            || atom("asn1_NOVALUE"),
            |extensions| list(extensions.iter().map(CertificateExtensionResult::to_term)),
        );
        let tbs = record(
            self.profile.tbs_tag(),
            vec![
                atom(version),
                integer_term(&self.tbs.serial),
                self.tbs.signature.to_term(self.profile.tbs_signature_tag()),
                self.tbs.issuer.to_term(),
                self.tbs.validity.to_term(),
                self.tbs.subject.to_term(),
                self.tbs.subject_public_key_info.to_term(),
                optional_binary(&self.tbs.issuer_unique_id),
                optional_binary(&self.tbs.subject_unique_id),
                extensions,
            ],
        );
        record(
            self.profile.certificate_tag(),
            vec![
                tbs,
                self.signature_algorithm
                    .to_term(self.profile.outer_signature_tag()),
                Term::binary(self.signature.clone()),
            ],
        )
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
impl CombinedCertificateResult {
    pub(crate) fn to_term(&self) -> Term {
        record(
            "cert",
            vec![Term::binary(self.der.clone()), self.certificate.to_term()],
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_atom<'build>(
    builder: &mut TermBuilder<'build>,
    name: &'static str,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.atom(Atom::known(name))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_binary<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Vec<u8>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.binary(OwnedBinaryBytes::from_vec(bytes))
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_integer<'build>(
    builder: &mut TermBuilder<'build>,
    value: BigInt,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.bigint(value)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_tuple<'build>(
    builder: &mut TermBuilder<'build>,
    fields: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    builder.tuple(fields)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_record<'build>(
    builder: &mut TermBuilder<'build>,
    name: &'static str,
    fields: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let tag = build_atom(builder, name)?;
    let mut values = Vec::new();
    values
        .try_reserve_exact(fields.len() + 1)
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    values.push(tag);
    values.extend_from_slice(fields);
    builder.tuple(&values)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_list<'build>(
    builder: &mut TermBuilder<'build>,
    values: &[BuiltTerm<'build>],
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for value in values.iter().rev().copied() {
        tail = builder.cons(value, tail)?;
    }
    Ok(tail)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_charlist<'build>(
    builder: &mut TermBuilder<'build>,
    bytes: Vec<u8>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut tail = builder.nil()?;
    for byte in bytes.into_iter().rev() {
        let head = builder.small(i64::from(byte))?;
        tail = builder.cons(head, tail)?;
    }
    Ok(tail)
}

#[cfg(feature = "term-heap-kernel-migration")]
impl Oid {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut arcs = Vec::new();
        arcs.try_reserve_exact(self.0.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for arc in self.0 {
            arcs.push(build_integer(builder, BigInt::from(arc))?);
        }
        build_tuple(builder, &arcs)
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl AlgorithmIdentifierResult {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
        tag: &'static str,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let oid = self.oid.build(builder)?;
        let parameters = match self.parameters {
            AlgorithmParameters::Absent => build_atom(builder, "asn1_NOVALUE")?,
            AlgorithmParameters::OpenType(bytes) => {
                let binary = build_binary(builder, bytes)?;
                build_record(builder, "asn1_OPENTYPE", &[binary])?
            }
        };
        build_record(builder, tag, &[oid, parameters])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl DistinguishedName {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let mut rdns = Vec::new();
        rdns.try_reserve_exact(self.rdns.len())
            .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
        for rdn in self.rdns {
            let mut values = Vec::new();
            values
                .try_reserve_exact(rdn.len())
                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
            for atav in rdn {
                let oid = atav.oid.build(builder)?;
                let value = atav.value.build(builder)?;
                values.push(build_record(
                    builder,
                    "AttributeTypeAndValue",
                    &[oid, value],
                )?);
            }
            rdns.push(build_list(builder, &values)?);
        }
        let rdns = build_list(builder, &rdns)?;
        let tag = build_atom(builder, "rdnSequence")?;
        build_tuple(builder, &[tag, rdns])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl AttributeValue {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::BareCharlist(bytes) => build_charlist(builder, bytes),
            Self::Utf8Binary(bytes) => {
                let tag = build_atom(builder, "utf8String")?;
                let binary = build_binary(builder, bytes)?;
                build_tuple(builder, &[tag, binary])
            }
            Self::NamedCharlist(kind, bytes) => {
                let tag = build_atom(builder, kind.atom_name())?;
                let chars = build_charlist(builder, bytes)?;
                build_tuple(builder, &[tag, chars])
            }
            Self::RawBinary(bytes) => build_binary(builder, bytes),
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl TimeValue {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let tag = build_atom(
            builder,
            match self.kind {
                TimeKind::Utc => "utcTime",
                TimeKind::General => "generalTime",
            },
        )?;
        let chars = build_charlist(builder, self.bytes)?;
        build_tuple(builder, &[tag, chars])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CertificateValidity {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let not_before = self.not_before.build(builder)?;
        let not_after = self.not_after.build(builder)?;
        build_record(builder, "Validity", &[not_before, not_after])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl PublicKeyParameters {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Absent => build_atom(builder, "asn1_NOVALUE"),
            Self::Null => build_atom(builder, "NULL"),
            Self::NamedCurve(oid) => {
                let tag = build_atom(builder, "namedCurve")?;
                let oid = oid.build(builder)?;
                build_tuple(builder, &[tag, oid])
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl SubjectPublicKeyInfoResult {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Bare {
                algorithm,
                key_bits,
            } => {
                let algorithm = algorithm.build(builder, "AlgorithmIdentifier")?;
                let key_bits = build_binary(builder, key_bits)?;
                build_record(builder, "SubjectPublicKeyInfo", &[algorithm, key_bits])
            }
            Self::Deep { algorithm, key } => {
                let oid = algorithm.oid.build(builder)?;
                let parameters = algorithm.parameters.build(builder)?;
                let algorithm = build_record(builder, "PublicKeyAlgorithm", &[oid, parameters])?;
                let key = match key {
                    CertificatePublicKey::Rsa {
                        modulus,
                        public_exponent,
                    } => {
                        let modulus = build_integer(builder, modulus)?;
                        let exponent = build_integer(builder, public_exponent)?;
                        build_record(builder, "RSAPublicKey", &[modulus, exponent])?
                    }
                    CertificatePublicKey::EcPoint(bytes) => {
                        let binary = build_binary(builder, bytes)?;
                        build_record(builder, "ECPoint", &[binary])?
                    }
                };
                build_record(builder, "OTPSubjectPublicKeyInfo", &[algorithm, key])
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl GeneralName {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let (tag, value) = match self {
            Self::Rfc822(bytes) => ("rfc822Name", build_charlist(builder, bytes)?),
            Self::Dns(bytes) => ("dNSName", build_charlist(builder, bytes)?),
            Self::Uri(bytes) => ("uniformResourceIdentifier", build_charlist(builder, bytes)?),
            Self::Ip(bytes) => ("iPAddress", build_binary(builder, bytes)?),
            Self::RegisteredId(oid) => ("registeredID", oid.build(builder)?),
            Self::DirectoryName(name) => ("directoryName", name.build(builder)?),
        };
        let tag = build_atom(builder, tag)?;
        build_tuple(builder, &[tag, value])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_optional_binary<'build>(
    builder: &mut TermBuilder<'build>,
    value: Option<Vec<u8>>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match value {
        Some(bytes) => build_binary(builder, bytes),
        None => build_atom(builder, "asn1_NOVALUE"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_optional_integer<'build>(
    builder: &mut TermBuilder<'build>,
    value: Option<BigInt>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    match value {
        Some(value) => build_integer(builder, value),
        None => build_atom(builder, "asn1_NOVALUE"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CertificateExtensionValue {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        match self {
            Self::Raw(bytes) | Self::SubjectKeyIdentifier(bytes) => build_binary(builder, bytes),
            Self::KeyUsage(flags) => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(flags.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for flag in flags {
                    values.push(build_atom(builder, flag.atom_name())?);
                }
                build_list(builder, &values)
            }
            Self::BasicConstraints { ca, path_len } => {
                let ca = build_atom(builder, if ca { "true" } else { "false" })?;
                let path_len = build_optional_integer(builder, path_len)?;
                build_record(builder, "BasicConstraints", &[ca, path_len])
            }
            Self::ExtendedKeyUsage(oids) => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(oids.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for oid in oids {
                    values.push(oid.build(builder)?);
                }
                build_list(builder, &values)
            }
            Self::SubjectAltName(names) => build_general_names(builder, names),
            Self::AuthorityKeyIdentifier {
                key_identifier,
                issuer,
                serial,
            } => {
                let key_identifier = build_optional_binary(builder, key_identifier)?;
                let issuer = match issuer {
                    Some(names) => build_general_names(builder, names)?,
                    None => build_atom(builder, "asn1_NOVALUE")?,
                };
                let serial = build_optional_integer(builder, serial)?;
                build_record(
                    builder,
                    "AuthorityKeyIdentifier",
                    &[key_identifier, issuer, serial],
                )
            }
            Self::CertificatePolicies(policies) => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(policies.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for policy in policies {
                    let oid = policy.oid.build(builder)?;
                    let qualifiers = match policy.qualifiers {
                        Some(qualifiers) => {
                            let mut values = Vec::new();
                            values
                                .try_reserve_exact(qualifiers.len())
                                .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                            for qualifier in qualifiers {
                                let oid = qualifier.oid.build(builder)?;
                                let uri = build_charlist(builder, qualifier.uri)?;
                                values.push(build_record(
                                    builder,
                                    "PolicyQualifierInfo",
                                    &[oid, uri],
                                )?);
                            }
                            build_list(builder, &values)
                        }
                        None => build_atom(builder, "asn1_NOVALUE"),
                    }?;
                    values.push(build_record(
                        builder,
                        "PolicyInformation",
                        &[oid, qualifiers],
                    )?);
                }
                build_list(builder, &values)
            }
            Self::AuthorityInfoAccess(descriptions) => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(descriptions.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for description in descriptions {
                    let method = description.method.build(builder)?;
                    let location = description.location.build(builder)?;
                    values.push(build_record(
                        builder,
                        "AccessDescription",
                        &[method, location],
                    )?);
                }
                build_list(builder, &values)
            }
        }
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn build_general_names<'build>(
    builder: &mut TermBuilder<'build>,
    names: Vec<GeneralName>,
) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(names.len())
        .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
    for name in names {
        values.push(name.build(builder)?);
    }
    build_list(builder, &values)
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CertificateExtensionResult {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let oid = self.oid.build(builder)?;
        let critical = build_atom(builder, if self.critical { "true" } else { "false" })?;
        let value = self.value.build(builder)?;
        build_record(builder, "Extension", &[oid, critical, value])
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CertificateResult {
    fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let version = build_atom(
            builder,
            match self.tbs.version {
                CertificateVersion::V1 => "v1",
                CertificateVersion::V2 => "v2",
                CertificateVersion::V3 => "v3",
            },
        )?;
        let serial = build_integer(builder, self.tbs.serial)?;
        let tbs_signature = self
            .tbs
            .signature
            .build(builder, self.profile.tbs_signature_tag())?;
        let issuer = self.tbs.issuer.build(builder)?;
        let validity = self.tbs.validity.build(builder)?;
        let subject = self.tbs.subject.build(builder)?;
        let spki = self.tbs.subject_public_key_info.build(builder)?;
        let issuer_unique_id = build_optional_binary(builder, self.tbs.issuer_unique_id)?;
        let subject_unique_id = build_optional_binary(builder, self.tbs.subject_unique_id)?;
        let extensions = match self.tbs.extensions {
            None => build_atom(builder, "asn1_NOVALUE")?,
            Some(extensions) => {
                let mut values = Vec::new();
                values
                    .try_reserve_exact(extensions.len())
                    .map_err(|_| RegionSetTermBuildRejection::Allocation)?;
                for extension in extensions {
                    values.push(extension.build(builder)?);
                }
                build_list(builder, &values)?
            }
        };
        let tbs = build_record(
            builder,
            self.profile.tbs_tag(),
            &[
                version,
                serial,
                tbs_signature,
                issuer,
                validity,
                subject,
                spki,
                issuer_unique_id,
                subject_unique_id,
                extensions,
            ],
        )?;
        let signature_algorithm = self
            .signature_algorithm
            .build(builder, self.profile.outer_signature_tag())?;
        let signature = build_binary(builder, self.signature)?;
        build_record(
            builder,
            self.profile.certificate_tag(),
            &[tbs, signature_algorithm, signature],
        )
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
impl CombinedCertificateResult {
    pub(crate) fn build<'build>(
        self,
        builder: &mut TermBuilder<'build>,
    ) -> Result<BuiltTerm<'build>, RegionSetTermBuildRejection> {
        let der = build_binary(builder, self.der)?;
        let certificate = self.certificate.build(builder)?;
        build_record(builder, "cert", &[der, certificate])
    }
}

#[cfg(all(test, feature = "term-heap-kernel-migration"))]
mod selected_tests {
    use core::convert::Infallible;

    use dreamvm_gc::{ProcessHeap, Rootset};
    use dreamvm_term::{
        PreparedTermBuildPlan, RegionSetNumber, RegionSetTermProjectionRejection, RegionSetTermRef,
        TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
    };

    use super::*;

    #[derive(Debug, Eq, PartialEq)]
    enum ObservedTerm {
        Integer(BigInt),
        Atom(String),
        Binary(Vec<u8>),
        Tuple(Vec<Self>),
        Cons(Box<Self>, Box<Self>),
        Nil,
    }

    fn observe_selected(
        term: &RegionSetTermRef<'_>,
    ) -> Result<ObservedTerm, RegionSetTermProjectionRejection> {
        if let Some(number) = term.as_number()? {
            return Ok(ObservedTerm::Integer(match number {
                RegionSetNumber::Small(value) => BigInt::from(value),
                RegionSetNumber::BigInt(value) => value,
                RegionSetNumber::Float(value) => {
                    panic!("certificate renderer produced float {value}")
                }
            }));
        }
        if let Some(atom) = term.as_atom()? {
            return Ok(ObservedTerm::Atom(atom.as_str().to_owned()));
        }
        if term.is_nil() {
            return Ok(ObservedTerm::Nil);
        }
        if let Some(bytes) = term.as_binary_bytes()? {
            return Ok(ObservedTerm::Binary(bytes));
        }
        if let Some(arity) = term.tuple_arity()? {
            let mut values = Vec::with_capacity(arity);
            for index in 0..arity {
                let value = term
                    .with_tuple_element(index, |child| observe_selected(&child))?
                    .expect("tuple arity guarantees one child")?;
                values.push(value);
            }
            return Ok(ObservedTerm::Tuple(values));
        }
        if let Some(pair) = term.with_cons(|head, tail| {
            Ok::<_, RegionSetTermProjectionRejection>((
                observe_selected(&head)?,
                observe_selected(&tail)?,
            ))
        })? {
            let (head, tail) = pair?;
            return Ok(ObservedTerm::Cons(Box::new(head), Box::new(tail)));
        }
        panic!("certificate renderer produced unsupported selected value")
    }

    fn oid(arcs: &[i64]) -> Oid {
        Oid(arcs.to_vec())
    }

    fn algorithm(parameters: AlgorithmParameters) -> AlgorithmIdentifierResult {
        AlgorithmIdentifierResult {
            oid: oid(&[1, 2, 840, 113_549, 1, 1, 11]),
            parameters,
        }
    }

    fn name(seed: u8) -> DistinguishedName {
        DistinguishedName {
            rdns: vec![
                vec![
                    AttributeTypeAndValueResult {
                        oid: oid(&[2, 5, 4, 3]),
                        value: AttributeValue::NamedCharlist(
                            Asn1StringKind::Printable,
                            vec![b'c', b'n', seed],
                        ),
                    },
                    AttributeTypeAndValueResult {
                        oid: oid(&[2, 5, 4, 10]),
                        value: AttributeValue::Utf8Binary(vec![0xe2, 0x98, 0x83, seed]),
                    },
                ],
                vec![
                    AttributeTypeAndValueResult {
                        oid: oid(&[2, 5, 4, 7]),
                        value: AttributeValue::BareCharlist(vec![b'c', b'i', b't', b'y']),
                    },
                    AttributeTypeAndValueResult {
                        oid: oid(&[2, 5, 4, 5]),
                        value: AttributeValue::RawBinary(vec![0x13, 0x01, seed]),
                    },
                ],
            ],
        }
    }

    fn representative_rsa() -> CombinedCertificateResult {
        let issuer = name(b'i');
        let directory_name = name(b'd');
        let huge: BigInt = (BigInt::from(1_u8) << 140) + BigInt::from(29_u8);
        CombinedCertificateResult {
            der: vec![0x30, 0x82, 0x01, 0x00],
            certificate: CertificateResult {
                profile: CertificateProfile::OtpDeep,
                tbs: TbsCertificateResult {
                    version: CertificateVersion::V3,
                    serial: huge.clone(),
                    signature: algorithm(AlgorithmParameters::OpenType(vec![0x05, 0x00])),
                    issuer,
                    validity: CertificateValidity {
                        not_before: TimeValue {
                            kind: TimeKind::Utc,
                            bytes: b"260101000000Z".to_vec(),
                        },
                        not_after: TimeValue {
                            kind: TimeKind::General,
                            bytes: b"20560101000000Z".to_vec(),
                        },
                    },
                    subject: name(b's'),
                    subject_public_key_info: SubjectPublicKeyInfoResult::Deep {
                        algorithm: PublicKeyAlgorithmResult {
                            oid: oid(&[1, 2, 840, 113_549, 1, 1, 1]),
                            parameters: PublicKeyParameters::Null,
                        },
                        key: CertificatePublicKey::Rsa {
                            modulus: (BigInt::from(1_u8) << 2048) - BigInt::from(159_u16),
                            public_exponent: BigInt::from(65_537_u32),
                        },
                    },
                    issuer_unique_id: Some(vec![0xaa, 0xbb]),
                    subject_unique_id: Some(vec![0xcc]),
                    extensions: Some(vec![
                        CertificateExtensionResult {
                            oid: oid(&[1, 2, 3, 4]),
                            critical: false,
                            value: CertificateExtensionValue::Raw(vec![0x30, 0x00]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 15]),
                            critical: true,
                            value: CertificateExtensionValue::KeyUsage(vec![
                                KeyUsageFlag::DigitalSignature,
                                KeyUsageFlag::KeyCertSign,
                                KeyUsageFlag::CrlSign,
                            ]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 19]),
                            critical: true,
                            value: CertificateExtensionValue::BasicConstraints {
                                ca: true,
                                path_len: Some(huge.clone()),
                            },
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 37]),
                            critical: false,
                            value: CertificateExtensionValue::ExtendedKeyUsage(vec![oid(&[
                                1, 3, 6, 1, 5, 5, 7, 3, 1,
                            ])]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 17]),
                            critical: false,
                            value: CertificateExtensionValue::SubjectAltName(vec![
                                GeneralName::Rfc822(b"root@example.test".to_vec()),
                                GeneralName::Dns(b"example.test".to_vec()),
                                GeneralName::Uri(b"https://example.test/ca".to_vec()),
                                GeneralName::Ip(vec![127, 0, 0, 1]),
                                GeneralName::RegisteredId(oid(&[1, 2, 3, 5])),
                                GeneralName::DirectoryName(directory_name.clone()),
                            ]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 14]),
                            critical: false,
                            value: CertificateExtensionValue::SubjectKeyIdentifier(vec![1, 2, 3]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 35]),
                            critical: false,
                            value: CertificateExtensionValue::AuthorityKeyIdentifier {
                                key_identifier: Some(vec![4, 5, 6]),
                                issuer: Some(vec![GeneralName::DirectoryName(directory_name)]),
                                serial: Some(huge),
                            },
                        },
                        CertificateExtensionResult {
                            oid: oid(&[2, 5, 29, 32]),
                            critical: false,
                            value: CertificateExtensionValue::CertificatePolicies(vec![
                                PolicyInformation {
                                    oid: oid(&[1, 2, 3, 6]),
                                    qualifiers: Some(vec![PolicyQualifier {
                                        oid: oid(&[1, 3, 6, 1, 5, 5, 7, 2, 1]),
                                        uri: b"https://example.test/cps".to_vec(),
                                    }]),
                                },
                                PolicyInformation {
                                    oid: oid(&[1, 2, 3, 7]),
                                    qualifiers: None,
                                },
                            ]),
                        },
                        CertificateExtensionResult {
                            oid: oid(&[1, 3, 6, 1, 5, 5, 7, 1, 1]),
                            critical: false,
                            value: CertificateExtensionValue::AuthorityInfoAccess(vec![
                                AccessDescription {
                                    method: oid(&[1, 3, 6, 1, 5, 5, 7, 48, 1]),
                                    location: GeneralName::Uri(
                                        b"http://ocsp.example.test".to_vec(),
                                    ),
                                },
                            ]),
                        },
                    ]),
                },
                signature_algorithm: algorithm(AlgorithmParameters::Absent),
                signature: vec![0xde, 0xad, 0xbe, 0xef],
            },
        }
    }

    fn representative_ec() -> CombinedCertificateResult {
        CombinedCertificateResult {
            der: vec![0x30, 0x01, 0x00],
            certificate: CertificateResult {
                profile: CertificateProfile::OtpDeep,
                tbs: TbsCertificateResult {
                    version: CertificateVersion::V1,
                    serial: BigInt::from(7_u8),
                    signature: algorithm(AlgorithmParameters::Absent),
                    issuer: name(b'e'),
                    validity: CertificateValidity {
                        not_before: TimeValue {
                            kind: TimeKind::Utc,
                            bytes: b"260101000000Z".to_vec(),
                        },
                        not_after: TimeValue {
                            kind: TimeKind::Utc,
                            bytes: b"270101000000Z".to_vec(),
                        },
                    },
                    subject: name(b'p'),
                    subject_public_key_info: SubjectPublicKeyInfoResult::Deep {
                        algorithm: PublicKeyAlgorithmResult {
                            oid: oid(&[1, 2, 840, 10_045, 2, 1]),
                            parameters: PublicKeyParameters::NamedCurve(oid(&[
                                1, 2, 840, 10_045, 3, 1, 7,
                            ])),
                        },
                        key: CertificatePublicKey::EcPoint(vec![4; 65]),
                    },
                    issuer_unique_id: None,
                    subject_unique_id: None,
                    extensions: None,
                },
                signature_algorithm: algorithm(AlgorithmParameters::Absent),
                signature: vec![0x30, 0x00],
            },
        }
    }

    fn assert_selected_certificate_shape(result: CombinedCertificateResult) {
        let expected_der = result.der.clone();
        let expected_serial = result.certificate.tbs.serial.clone();
        let expected_version = match result.certificate.tbs.version {
            CertificateVersion::V1 => "v1",
            CertificateVersion::V2 => "v2",
            CertificateVersion::V3 => "v3",
        };
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let built = result.build(builder)?;
            builder.select_result(built)
        })
        .expect("certificate result forms one semantic build plan");
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut output = heap.with_term_scope(|scope| scope.nil());
        let commit = heap
            .with_term_scope(|mut scope| {
                scope
                    .prepare_term_build(
                        &lease,
                        plan,
                        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                            .unwrap(),
                        |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                        |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                    )
                    .unwrap()
                    .build()
            })
            .expect("certificate plan installs in a real process RegionSet");
        commit.into_parts().0.publish_into(&mut output);
        let actual = heap
            .with_term_scope(|mut scope| {
                scope.with_term_ref(output, |term| observe_selected(&term))
            })
            .unwrap()
            .unwrap();
        let ObservedTerm::Tuple(outer) = actual else {
            panic!("certificate result must be a record tuple");
        };
        assert!(matches!(&outer[0], ObservedTerm::Atom(tag) if tag == "cert"));
        assert_eq!(outer[1], ObservedTerm::Binary(expected_der));
        let ObservedTerm::Tuple(certificate) = &outer[2] else {
            panic!("certificate payload must be a record tuple");
        };
        assert!(matches!(&certificate[0], ObservedTerm::Atom(tag) if tag == "OTPCertificate"));
        let ObservedTerm::Tuple(tbs) = &certificate[1] else {
            panic!("certificate body must be a record tuple");
        };
        assert!(matches!(&tbs[0], ObservedTerm::Atom(tag) if tag == "OTPTBSCertificate"));
        assert!(matches!(&tbs[1], ObservedTerm::Atom(version) if version == expected_version));
        assert_eq!(tbs[2], ObservedTerm::Integer(expected_serial));
    }

    #[test]
    fn real_process_heap_materializer_preserves_certificate_fields() {
        assert_selected_certificate_shape(representative_rsa());
        assert_selected_certificate_shape(representative_ec());
    }

    #[test]
    fn destination_preparation_rejection_leaves_process_heap_unchanged() {
        let result = representative_rsa();
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let built = result.build(builder)?;
            builder.select_result(built)
        })
        .unwrap();
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let output = heap.with_term_scope(|scope| scope.nil());
        let before = heap.observation();

        let rejected = heap.with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_atom| Err::<dreamvm_term::AtomIndex, _>("reject atom resolution"),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .is_err()
        });

        assert!(rejected);
        assert_eq!(heap.observation(), before);
        heap.with_term_scope(|mut scope| {
            scope.with_term_ref(output, |term| assert!(term.is_nil()))
        })
        .unwrap();
    }
}
