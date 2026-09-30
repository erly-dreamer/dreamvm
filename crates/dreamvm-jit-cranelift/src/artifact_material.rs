use dreamvm_ir::{BsFieldFlags, BsMatchCommand, DreamModule, ModuleValue, Register};
use dreamvm_native_code::{ArtifactManifestError, ArtifactMaterial, ArtifactMaterialKind};
use erly_etf::Term;

use crate::context::MaterialOperand;

const MATERIAL_MAGIC: &[u8; 8] = b"DREAMMAT";
const MATERIAL_ENCODING_VERSION: u16 = 2;
const MATERIAL_HEADER_LEN: usize = 20;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ArtifactMaterialEncodingError {
    #[error("material kind {kind:?} has unavailable historical map canonicality")]
    HistoricalMapCanonicalityUnavailable { kind: ArtifactMaterialKind },
    #[error("material kind {kind:?} contains a noncanonical ETF term")]
    NonCanonicalTermEtf { kind: ArtifactMaterialKind },
    #[error("material kind {kind:?} canonicality scratch allocation failed")]
    CanonicalityScratchAllocation { kind: ArtifactMaterialKind },
    #[error("material kind {kind:?} contains too many elements: {count}")]
    TooManyElements {
        kind: ArtifactMaterialKind,
        count: usize,
    },
    #[error("operand encoding literal reference ordinal {ordinal} does not fit u32")]
    MaterialReferenceOutOfRange { ordinal: usize },
    #[error("operand encoding literal reference ordinal {ordinal} does not name a literal")]
    InvalidLiteralReference { ordinal: usize },
    #[error("module value coordinate does not belong to the serialized module image")]
    ForeignModuleValueCoordinate,
}

/// One decoded operand from a static artifact material table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedArtifactOperand {
    /// Exact immediate word consumed by the generated helper.
    Immediate(u64),
    /// Dense ordinal of a literal material in the owning definition.
    Literal(u32),
}

/// Inspect one canonical static artifact material without a VM term owner.
///
/// Scalar literals and map-free compound ETF retain their encoded identity.
/// Arbitrary loaded compounds, including maps, retain their exact module-image
/// coordinates. Historical map-bearing ETF cannot recover VM atom-table order
/// and returns a typed unavailable-canonicality error.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedArtifactMaterial {
    /// One portable ETF literal with recoverable canonical bytes. Historical
    /// map-bearing ETF is unavailable; loaded maps use module-image coordinates.
    Literal(Term),
    /// Dense select values and their exact BEAM labels.
    SelectCases(Vec<(Term, u32)>),
    /// Immediate words and dense literal references.
    OperandEncoding(Vec<DecodedArtifactOperand>),
    /// Typed bit-syntax match commands.
    BitSyntaxCommands(Vec<BsMatchCommand>),
    /// One exact ordinal in the owning module's portable term image.
    ModuleValueCoordinate(u32),
    /// Portable module values and their exact BEAM labels.
    ModuleSelectCases(Vec<(DecodedArtifactModuleValue, u32)>),
}

/// One portable module value decoded from a static artifact.
///
/// Atom and compound coordinates remain private image ordinals until the
/// inspection qualifies them against the exact owning module image. They do
/// not expose a runtime owner or executable binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodedArtifactModuleValue {
    /// A resident small integer.
    Small(i64),
    /// Ordinal in the owning module's portable atom image.
    Atom(u32),
    /// The empty list.
    Nil,
    /// Ordinal in the owning module's portable term image.
    Image(u32),
}

/// Why a retained static artifact material cannot be decoded.
#[derive(Debug, thiserror::Error)]
pub enum StaticArtifactMaterialDecodeError {
    /// The bytes do not match the identity recorded in the artifact manifest.
    #[error(transparent)]
    Identity(#[from] ArtifactManifestError),
    /// The fixed material prefix did not match.
    #[error("invalid static artifact material magic")]
    InvalidMagic,
    /// The material encoding version is not supported.
    #[error("unsupported static artifact material encoding version {0}")]
    UnsupportedVersion(u16),
    /// The encoded material kind differs from the manifest record.
    #[error("static artifact material kind {actual} does not match {expected:?}")]
    KindMismatch {
        /// Kind recorded by the validated manifest.
        expected: ArtifactMaterialKind,
        /// Raw kind byte carried by the material envelope.
        actual: u8,
    },
    /// Reserved envelope flags must remain zero.
    #[error("static artifact material reserved flags are nonzero: {0:#04x}")]
    NonzeroFlags(u8),
    /// A declared byte length cannot be represented on this host.
    #[error("static artifact material {what} length does not fit this host: {value}")]
    HostSize {
        /// Field being converted.
        what: &'static str,
        /// Encoded value.
        value: u64,
    },
    /// The envelope or payload ended before a complete value was present.
    #[error("truncated static artifact material")]
    Truncated,
    /// The declared payload length does not consume the complete blob.
    #[error(
        "static artifact material payload length mismatch: declared {declared}, actual {actual}"
    )]
    PayloadLengthMismatch {
        /// Payload bytes named by the envelope.
        declared: usize,
        /// Payload bytes physically present.
        actual: usize,
    },
    /// A literal or select key is not canonical one-term ETF.
    #[error("static artifact {kind:?} ETF payload is invalid: {source}")]
    TermEtf {
        /// Material family containing the term.
        kind: ArtifactMaterialKind,
        /// ETF decoder failure.
        #[source]
        source: erly_etf::DecodeError,
    },
    /// An ETF field contains bytes after its first complete term.
    #[error(
        "static artifact {kind:?} ETF field has trailing bytes: consumed {consumed} of {encoded}"
    )]
    TrailingTermBytes {
        /// Material family containing the term.
        kind: ArtifactMaterialKind,
        /// Bytes consumed by the one-term decoder.
        consumed: usize,
        /// Bytes present in the length-delimited field.
        encoded: usize,
    },
    /// A term decodes but does not use the emitter's canonical ETF bytes.
    #[error("static artifact {kind:?} ETF field is not canonically encoded")]
    NonCanonicalTermEtf {
        /// Material family containing the term.
        kind: ArtifactMaterialKind,
    },
    /// Historical ETF maps need VM atom-table ordering that passive inspection
    /// cannot recover. Loaded map values retain their module-image coordinates.
    #[error("static artifact {kind:?} historical map canonicality is unavailable")]
    HistoricalMapCanonicalityUnavailable {
        /// Material family containing the map-bearing term.
        kind: ArtifactMaterialKind,
    },
    /// The iterative canonicality walk could not reserve its host scratch.
    #[error("static artifact {kind:?} canonicality scratch allocation failed")]
    CanonicalityScratchAllocation {
        /// Material family containing the term.
        kind: ArtifactMaterialKind,
    },
    /// An operand tag is outside the versioned inventory.
    #[error("unknown static artifact operand tag {0}")]
    UnknownOperandTag(u8),
    /// A bit-syntax command tag is outside the versioned inventory.
    #[error("unknown static artifact bit-syntax command tag {0}")]
    UnknownBitSyntaxTag(u8),
    /// A bit-syntax flag uses a reserved bit.
    #[error("static artifact bit-syntax flags use reserved bits: {0:#04x}")]
    InvalidBitSyntaxFlags(u8),
    /// An optional-size tag is neither absent nor present.
    #[error("unknown static artifact optional-size tag {0}")]
    UnknownOptionalSizeTag(u8),
    /// A register tag is neither X nor Y.
    #[error("unknown static artifact register tag {0}")]
    UnknownRegisterTag(u8),
    /// A module-value tag is outside the versioned inventory.
    #[error("unknown static artifact module-value tag {0}")]
    UnknownModuleValueTag(u8),
    /// Complete records were followed by unconsumed payload bytes.
    #[error("static artifact {kind:?} payload has {trailing} trailing bytes")]
    TrailingPayload {
        /// Material family being decoded.
        kind: ArtifactMaterialKind,
        /// Unconsumed payload byte count.
        trailing: usize,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SerializedArtifactMaterial {
    kind: ArtifactMaterialKind,
    bytes: Vec<u8>,
}

/// Validate and decode one material blob named by a static artifact manifest.
///
/// The manifest identity is checked before parsing. Decoding grows result
/// vectors only after each complete record is present, so a large count in a
/// truncated blob cannot drive an allocation of that declared size.
///
/// # Errors
///
/// Returns [`StaticArtifactMaterialDecodeError::Identity`] when `bytes` does
/// not match the identity recorded in `expected`'s manifest entry;
/// `InvalidMagic` or `UnsupportedVersion` when the envelope header does not
/// start with `DREAMMAT` or names an encoding version this build does not
/// know; `KindMismatch` when the envelope's kind byte disagrees with
/// `expected.kind()`; `NonzeroFlags` when the envelope's reserved flag bits
/// are set; `HostSize` when a declared length does not fit `usize` on this
/// host; `Truncated` when the envelope or payload ends before a complete
/// value is read; `PayloadLengthMismatch` when the declared payload length
/// does not consume the whole blob; `TermEtf` when an embedded ETF term
/// fails to decode; `TrailingTermBytes` when an ETF field has bytes left
/// over after its one term; `NonCanonicalTermEtf` for noncanonical integer,
/// bitstring or list structure or bytes; `HistoricalMapCanonicalityUnavailable`
/// for historical map-bearing ETF; `CanonicalityScratchAllocation` for refused
/// iterative host scratch; `UnknownOperandTag`,
/// `UnknownBitSyntaxTag`, or `UnknownRegisterTag` when a tag byte falls
/// outside this build's versioned inventory; `InvalidBitSyntaxFlags` when a
/// bit-syntax flag byte sets a reserved bit; `UnknownOptionalSizeTag` when
/// an optional-size discriminant is neither the absent nor present tag; and
/// `TrailingPayload` when complete records are followed by unconsumed
/// payload bytes.
pub fn decode_static_artifact_material(
    expected: ArtifactMaterial,
    bytes: &[u8],
) -> Result<DecodedArtifactMaterial, StaticArtifactMaterialDecodeError> {
    expected.validate_bytes(bytes)?;
    let payload = decode_envelope(expected.kind(), bytes)?;
    let mut decoder = MaterialDecoder::new(payload);
    let decoded = match expected.kind() {
        ArtifactMaterialKind::LiteralEtf => {
            DecodedArtifactMaterial::Literal(decode_term(expected.kind(), payload)?)
        }
        ArtifactMaterialKind::SelectCases => {
            let count = decoder.u32()?;
            let mut cases = Vec::new();
            for _ in 0..count {
                let etf_len = decoder.host_len("select-case ETF bytes")?;
                let value = decode_term(expected.kind(), decoder.bytes(etf_len)?)?;
                let label = decoder.u32()?;
                cases.push((value, label));
            }
            decoder.finish(expected.kind())?;
            DecodedArtifactMaterial::SelectCases(cases)
        }
        ArtifactMaterialKind::OperandEncoding => {
            let count = decoder.u32()?;
            let mut operands = Vec::new();
            for _ in 0..count {
                operands.push(match decoder.u8()? {
                    1 => DecodedArtifactOperand::Immediate(decoder.u64()?),
                    2 => DecodedArtifactOperand::Literal(decoder.u32()?),
                    tag => return Err(StaticArtifactMaterialDecodeError::UnknownOperandTag(tag)),
                });
            }
            decoder.finish(expected.kind())?;
            DecodedArtifactMaterial::OperandEncoding(operands)
        }
        ArtifactMaterialKind::BitSyntaxCommands => {
            let count = decoder.u32()?;
            let mut commands = Vec::new();
            for _ in 0..count {
                commands.push(decode_bs_command(&mut decoder)?);
            }
            decoder.finish(expected.kind())?;
            DecodedArtifactMaterial::BitSyntaxCommands(commands)
        }
        ArtifactMaterialKind::ModuleValueCoordinate => {
            let ordinal = decoder.u32()?;
            decoder.finish(expected.kind())?;
            DecodedArtifactMaterial::ModuleValueCoordinate(ordinal)
        }
        ArtifactMaterialKind::ModuleSelectCases => {
            let count = decoder.u32()?;
            let mut cases = Vec::new();
            for _ in 0..count {
                let value = decode_module_value(&mut decoder)?;
                let label = decoder.u32()?;
                cases.push((value, label));
            }
            decoder.finish(expected.kind())?;
            DecodedArtifactMaterial::ModuleSelectCases(cases)
        }
    };
    Ok(decoded)
}

fn decode_module_value(
    decoder: &mut MaterialDecoder<'_>,
) -> Result<DecodedArtifactModuleValue, StaticArtifactMaterialDecodeError> {
    Ok(match decoder.u8()? {
        1 => DecodedArtifactModuleValue::Small(decoder.i64()?),
        2 => DecodedArtifactModuleValue::Atom(decoder.u32()?),
        3 => DecodedArtifactModuleValue::Nil,
        4 => DecodedArtifactModuleValue::Image(decoder.u32()?),
        tag => {
            return Err(StaticArtifactMaterialDecodeError::UnknownModuleValueTag(
                tag,
            ));
        }
    })
}

fn decode_envelope(
    expected: ArtifactMaterialKind,
    bytes: &[u8],
) -> Result<&[u8], StaticArtifactMaterialDecodeError> {
    if bytes.len() < MATERIAL_HEADER_LEN {
        return Err(StaticArtifactMaterialDecodeError::Truncated);
    }
    if &bytes[..MATERIAL_MAGIC.len()] != MATERIAL_MAGIC {
        return Err(StaticArtifactMaterialDecodeError::InvalidMagic);
    }
    let version = u16::from_le_bytes(
        bytes[8..10]
            .try_into()
            .expect("length check covers material version"),
    );
    if version != MATERIAL_ENCODING_VERSION {
        return Err(StaticArtifactMaterialDecodeError::UnsupportedVersion(
            version,
        ));
    }
    if bytes[10] != expected as u8 {
        return Err(StaticArtifactMaterialDecodeError::KindMismatch {
            expected,
            actual: bytes[10],
        });
    }
    if bytes[11] != 0 {
        return Err(StaticArtifactMaterialDecodeError::NonzeroFlags(bytes[11]));
    }
    let encoded_len = u64::from_le_bytes(
        bytes[12..20]
            .try_into()
            .expect("length check covers material payload length"),
    );
    let declared =
        usize::try_from(encoded_len).map_err(|_| StaticArtifactMaterialDecodeError::HostSize {
            what: "payload",
            value: encoded_len,
        })?;
    let actual = bytes.len() - MATERIAL_HEADER_LEN;
    if declared != actual {
        return Err(StaticArtifactMaterialDecodeError::PayloadLengthMismatch { declared, actual });
    }
    Ok(&bytes[MATERIAL_HEADER_LEN..])
}

fn decode_term(
    kind: ArtifactMaterialKind,
    bytes: &[u8],
) -> Result<Term, StaticArtifactMaterialDecodeError> {
    let term = erly_etf::decode_with_prefix(bytes).map_err(|source| match source {
        erly_etf::DecodeError::TrailingBytes(remaining) => {
            StaticArtifactMaterialDecodeError::TrailingTermBytes {
                kind,
                consumed: bytes.len() - remaining,
                encoded: bytes.len(),
            }
        }
        source => StaticArtifactMaterialDecodeError::TermEtf { kind, source },
    })?;
    validate_material_term(&term).map_err(|failure| match failure {
        MaterialTermRejection::NonCanonical => {
            StaticArtifactMaterialDecodeError::NonCanonicalTermEtf { kind }
        }
        MaterialTermRejection::HistoricalMap => {
            StaticArtifactMaterialDecodeError::HistoricalMapCanonicalityUnavailable { kind }
        }
        MaterialTermRejection::ScratchAllocation => {
            StaticArtifactMaterialDecodeError::CanonicalityScratchAllocation { kind }
        }
    })?;
    let canonical = erly_etf::encode_with_prefix(&term);
    if canonical != bytes {
        return Err(StaticArtifactMaterialDecodeError::NonCanonicalTermEtf { kind });
    }
    Ok(term)
}

// This checks structural forms erased by the former VM term projection.
// The shared codec remains the only parser and byte encoder. Each iteration
// visits one retained value; scratch holds only borrowed descendants and grows
// fallibly with the input. There is no graph or nesting-depth ceiling.
enum MaterialTermRejection {
    NonCanonical,
    HistoricalMap,
    ScratchAllocation,
}

fn validate_material_term(root: &Term) -> Result<(), MaterialTermRejection> {
    let mut pending = Vec::new();
    pending
        .try_reserve_exact(1)
        .map_err(|_| MaterialTermRejection::ScratchAllocation)?;
    pending.push(root);
    while let Some(term) = pending.pop() {
        let child_count = match term {
            Term::Tuple(values) => values.len(),
            Term::List { elements, .. } => elements
                .len()
                .checked_add(1)
                .ok_or(MaterialTermRejection::ScratchAllocation)?,
            Term::NativeRecord(record) => record.fields.len(),
            Term::NewFun(fun) => fun.free_vars.len(),
            _ => 0,
        };
        pending
            .try_reserve(child_count)
            .map_err(|_| MaterialTermRejection::ScratchAllocation)?;
        match term {
            Term::Integer(value) if u8::try_from(*value).is_ok() => {
                return Err(MaterialTermRejection::NonCanonical);
            }
            Term::BigInt(value) => {
                if value.digits.is_empty()
                    || value.digits.last() == Some(&0)
                    || erly_etf::term_to_i64(term)
                        .and_then(|value| i32::try_from(value).ok())
                        .is_some()
                {
                    return Err(MaterialTermRejection::NonCanonical);
                }
            }
            Term::BitBinary(value) => {
                let bits = value.bits_in_last_byte();
                if !(1..8).contains(&bits)
                    || value
                        .bytes()
                        .last()
                        .is_some_and(|last| last & ((1u8 << (8 - bits)) - 1) != 0)
                {
                    return Err(MaterialTermRejection::NonCanonical);
                }
            }
            Term::Tuple(values) => pending.extend(values),
            Term::List { elements, tail } => {
                // A VM cons chain has no ETF segmentation boundaries. Empty
                // segments and list-valued tails cannot be its canonical image.
                if elements.is_empty() || matches!(tail.as_ref(), Term::List { .. }) {
                    return Err(MaterialTermRejection::NonCanonical);
                }
                pending.extend(elements);
                pending.push(tail);
            }
            Term::Map(_) => return Err(MaterialTermRejection::HistoricalMap),
            Term::NativeRecord(record) => {
                pending.extend(record.fields.iter().map(|(_, value)| value))
            }
            Term::NewFun(fun) => pending.extend(&fun.free_vars),
            Term::SmallInteger(_)
            | Term::Integer(_)
            | Term::Float(_)
            | Term::Atom(_)
            | Term::Nil
            | Term::Binary(_)
            | Term::Pid(_)
            | Term::Port(_)
            | Term::Reference(_)
            | Term::Export(_) => {}
        }
    }
    Ok(())
}

fn decode_bs_command(
    decoder: &mut MaterialDecoder<'_>,
) -> Result<BsMatchCommand, StaticArtifactMaterialDecodeError> {
    let tag = decoder.u8()?;
    Ok(match tag {
        11 => BsMatchCommand::NeverMatches,
        1 => BsMatchCommand::EnsureAtLeast {
            size: decoder.u64()?,
            unit: decoder.u32()?,
        },
        2 => BsMatchCommand::EnsureExactly {
            stride: decoder.u64()?,
        },
        3 => BsMatchCommand::Integer {
            live: decoder.u32()?,
            flags: decode_bs_flags(decoder.u8()?)?,
            size: decoder.u64()?,
            unit: decoder.u32()?,
            dst: decode_register(decoder)?,
        },
        4 => {
            let live = decoder.u32()?;
            let flags = decode_bs_flags(decoder.u8()?)?;
            let size = match decoder.u8()? {
                0 => None,
                1 => Some(decoder.u64()?),
                tag => {
                    return Err(StaticArtifactMaterialDecodeError::UnknownOptionalSizeTag(
                        tag,
                    ));
                }
            };
            BsMatchCommand::Binary {
                live,
                flags,
                size,
                unit: decoder.u32()?,
                dst: decode_register(decoder)?,
            }
        }
        5 => BsMatchCommand::Eq {
            bits: decoder.u64()?,
            value: decoder.i64()?,
        },
        6 => BsMatchCommand::Skip {
            stride: decoder.u64()?,
        },
        7 => BsMatchCommand::GetTail {
            live: decoder.u32()?,
            unit: decoder.u32()?,
            dst: decode_register(decoder)?,
        },
        8 => BsMatchCommand::Utf8 {
            live: decoder.u32()?,
            flags: decode_bs_flags(decoder.u8()?)?,
            dst: decode_register(decoder)?,
        },
        9 => BsMatchCommand::Utf16 {
            live: decoder.u32()?,
            flags: decode_bs_flags(decoder.u8()?)?,
            dst: decode_register(decoder)?,
        },
        10 => BsMatchCommand::Utf32 {
            live: decoder.u32()?,
            flags: decode_bs_flags(decoder.u8()?)?,
            dst: decode_register(decoder)?,
        },
        tag => {
            return Err(StaticArtifactMaterialDecodeError::UnknownBitSyntaxTag(tag));
        }
    })
}

fn decode_bs_flags(encoded: u8) -> Result<BsFieldFlags, StaticArtifactMaterialDecodeError> {
    if encoded & !0b111 != 0 {
        return Err(StaticArtifactMaterialDecodeError::InvalidBitSyntaxFlags(
            encoded,
        ));
    }
    Ok(BsFieldFlags {
        little: encoded & 1 != 0,
        signed: encoded & 2 != 0,
        native: encoded & 4 != 0,
    })
}

fn decode_register(
    decoder: &mut MaterialDecoder<'_>,
) -> Result<Register, StaticArtifactMaterialDecodeError> {
    let kind = decoder.u8()?;
    let index = decoder.u16()?;
    match kind {
        1 => Ok(Register::X(index)),
        2 => Ok(Register::Y(index)),
        tag => Err(StaticArtifactMaterialDecodeError::UnknownRegisterTag(tag)),
    }
}

struct MaterialDecoder<'a> {
    bytes: &'a [u8],
    cursor: usize,
}

impl<'a> MaterialDecoder<'a> {
    const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, cursor: 0 }
    }

    fn bytes(&mut self, len: usize) -> Result<&'a [u8], StaticArtifactMaterialDecodeError> {
        let end = self
            .cursor
            .checked_add(len)
            .ok_or(StaticArtifactMaterialDecodeError::Truncated)?;
        let value = self
            .bytes
            .get(self.cursor..end)
            .ok_or(StaticArtifactMaterialDecodeError::Truncated)?;
        self.cursor = end;
        Ok(value)
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], StaticArtifactMaterialDecodeError> {
        self.bytes(N)?
            .try_into()
            .map_err(|_| StaticArtifactMaterialDecodeError::Truncated)
    }

    fn u8(&mut self) -> Result<u8, StaticArtifactMaterialDecodeError> {
        Ok(self.take::<1>()?[0])
    }

    fn u16(&mut self) -> Result<u16, StaticArtifactMaterialDecodeError> {
        Ok(u16::from_le_bytes(self.take()?))
    }

    fn u32(&mut self) -> Result<u32, StaticArtifactMaterialDecodeError> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn u64(&mut self) -> Result<u64, StaticArtifactMaterialDecodeError> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn i64(&mut self) -> Result<i64, StaticArtifactMaterialDecodeError> {
        Ok(i64::from_le_bytes(self.take()?))
    }

    fn host_len(&mut self, what: &'static str) -> Result<usize, StaticArtifactMaterialDecodeError> {
        let value = self.u64()?;
        usize::try_from(value)
            .map_err(|_| StaticArtifactMaterialDecodeError::HostSize { what, value })
    }

    fn finish(&self, kind: ArtifactMaterialKind) -> Result<(), StaticArtifactMaterialDecodeError> {
        if self.cursor == self.bytes.len() {
            Ok(())
        } else {
            Err(StaticArtifactMaterialDecodeError::TrailingPayload {
                kind,
                trailing: self.bytes.len() - self.cursor,
            })
        }
    }
}

impl SerializedArtifactMaterial {
    pub(crate) fn literal_etf(value: &Term) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::LiteralEtf;
        let payload = encode_term(kind, value)?;
        Ok(Self::from_payload(kind, &payload))
    }

    pub(crate) fn select_cases(
        cases: &[(Term, u32)],
    ) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::SelectCases;
        let count = u32::try_from(cases.len()).map_err(|_| {
            ArtifactMaterialEncodingError::TooManyElements {
                kind,
                count: cases.len(),
            }
        })?;
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for (value, label) in cases {
            let etf = encode_term(kind, value)?;
            payload.extend_from_slice(&(etf.len() as u64).to_le_bytes());
            payload.extend_from_slice(&etf);
            payload.extend_from_slice(&label.to_le_bytes());
        }
        Ok(Self::from_payload(kind, &payload))
    }

    pub(crate) fn module_value_coordinate(
        module: &DreamModule,
        value: ModuleValue,
    ) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::ModuleValueCoordinate;
        let ModuleValue::Image(index) = value else {
            return Err(ArtifactMaterialEncodingError::ForeignModuleValueCoordinate);
        };
        let ordinal = module
            .literal_image
            .indices()
            .position(|candidate| candidate == index)
            .and_then(|ordinal| u32::try_from(ordinal).ok())
            .ok_or(ArtifactMaterialEncodingError::ForeignModuleValueCoordinate)?;
        Ok(Self::from_payload(kind, &ordinal.to_le_bytes()))
    }

    pub(crate) fn module_select_cases(
        module: &DreamModule,
        cases: &[(ModuleValue, u32)],
    ) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::ModuleSelectCases;
        let count = u32::try_from(cases.len()).map_err(|_| {
            ArtifactMaterialEncodingError::TooManyElements {
                kind,
                count: cases.len(),
            }
        })?;
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for (value, label) in cases {
            encode_module_value(module, *value, &mut payload)?;
            payload.extend_from_slice(&label.to_le_bytes());
        }
        Ok(Self::from_payload(kind, &payload))
    }

    pub(crate) fn operand_encoding(
        operands: &[MaterialOperand],
    ) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::OperandEncoding;
        let count = u32::try_from(operands.len()).map_err(|_| {
            ArtifactMaterialEncodingError::TooManyElements {
                kind,
                count: operands.len(),
            }
        })?;
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for operand in operands {
            match *operand {
                MaterialOperand::Immediate(value) => {
                    payload.push(1);
                    payload.extend_from_slice(&value.to_le_bytes());
                }
                MaterialOperand::Literal(material) => {
                    let ordinal = u32::try_from(material.ordinal()).map_err(|_| {
                        ArtifactMaterialEncodingError::MaterialReferenceOutOfRange {
                            ordinal: material.ordinal(),
                        }
                    })?;
                    payload.push(2);
                    payload.extend_from_slice(&ordinal.to_le_bytes());
                }
            }
        }
        Ok(Self::from_payload(kind, &payload))
    }

    pub(crate) fn bit_syntax_commands(
        commands: &[BsMatchCommand],
    ) -> Result<Self, ArtifactMaterialEncodingError> {
        let kind = ArtifactMaterialKind::BitSyntaxCommands;
        let count = u32::try_from(commands.len()).map_err(|_| {
            ArtifactMaterialEncodingError::TooManyElements {
                kind,
                count: commands.len(),
            }
        })?;
        let mut payload = Vec::new();
        payload.extend_from_slice(&count.to_le_bytes());
        for command in commands {
            match command {
                BsMatchCommand::NeverMatches => payload.push(11),
                BsMatchCommand::EnsureAtLeast { size, unit } => {
                    payload.push(1);
                    payload.extend_from_slice(&size.to_le_bytes());
                    payload.extend_from_slice(&unit.to_le_bytes());
                }
                BsMatchCommand::EnsureExactly { stride } => {
                    payload.push(2);
                    payload.extend_from_slice(&stride.to_le_bytes());
                }
                BsMatchCommand::Integer {
                    live,
                    flags,
                    size,
                    unit,
                    dst,
                } => {
                    payload.push(3);
                    payload.extend_from_slice(&live.to_le_bytes());
                    payload.push(encode_bs_flags(*flags));
                    payload.extend_from_slice(&size.to_le_bytes());
                    payload.extend_from_slice(&unit.to_le_bytes());
                    encode_register(&mut payload, *dst);
                }
                BsMatchCommand::Binary {
                    live,
                    flags,
                    size,
                    unit,
                    dst,
                } => {
                    payload.push(4);
                    payload.extend_from_slice(&live.to_le_bytes());
                    payload.push(encode_bs_flags(*flags));
                    match size {
                        Some(size) => {
                            payload.push(1);
                            payload.extend_from_slice(&size.to_le_bytes());
                        }
                        None => payload.push(0),
                    }
                    payload.extend_from_slice(&unit.to_le_bytes());
                    encode_register(&mut payload, *dst);
                }
                BsMatchCommand::Eq { bits, value } => {
                    payload.push(5);
                    payload.extend_from_slice(&bits.to_le_bytes());
                    payload.extend_from_slice(&value.to_le_bytes());
                }
                BsMatchCommand::Skip { stride } => {
                    payload.push(6);
                    payload.extend_from_slice(&stride.to_le_bytes());
                }
                BsMatchCommand::GetTail { live, unit, dst } => {
                    payload.push(7);
                    payload.extend_from_slice(&live.to_le_bytes());
                    payload.extend_from_slice(&unit.to_le_bytes());
                    encode_register(&mut payload, *dst);
                }
                BsMatchCommand::Utf8 { live, flags, dst } => {
                    encode_utf_command(&mut payload, 8, *live, *flags, *dst);
                }
                BsMatchCommand::Utf16 { live, flags, dst } => {
                    encode_utf_command(&mut payload, 9, *live, *flags, *dst);
                }
                BsMatchCommand::Utf32 { live, flags, dst } => {
                    encode_utf_command(&mut payload, 10, *live, *flags, *dst);
                }
            }
        }
        Ok(Self::from_payload(kind, &payload))
    }

    fn from_payload(kind: ArtifactMaterialKind, payload: &[u8]) -> Self {
        let mut bytes = Vec::with_capacity(MATERIAL_HEADER_LEN + payload.len());
        bytes.extend_from_slice(MATERIAL_MAGIC);
        bytes.extend_from_slice(&MATERIAL_ENCODING_VERSION.to_le_bytes());
        bytes.push(kind as u8);
        bytes.push(0);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(payload);
        Self { kind, bytes }
    }

    pub(crate) const fn kind(&self) -> ArtifactMaterialKind {
        self.kind
    }

    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub(crate) fn identity(&self) -> ArtifactMaterial {
        ArtifactMaterial::from_bytes(self.kind, &self.bytes)
    }
}

fn encode_module_value(
    module: &DreamModule,
    value: ModuleValue,
    payload: &mut Vec<u8>,
) -> Result<(), ArtifactMaterialEncodingError> {
    match value {
        ModuleValue::Small(value) => {
            payload.push(1);
            payload.extend_from_slice(&value.to_le_bytes());
        }
        ModuleValue::Atom(index) => {
            let ordinal = module
                .atom_image
                .indices()
                .position(|candidate| candidate == index)
                .and_then(|ordinal| u32::try_from(ordinal).ok())
                .ok_or(ArtifactMaterialEncodingError::ForeignModuleValueCoordinate)?;
            payload.push(2);
            payload.extend_from_slice(&ordinal.to_le_bytes());
        }
        ModuleValue::Nil => payload.push(3),
        ModuleValue::Image(index) => {
            let ordinal = module
                .literal_image
                .indices()
                .position(|candidate| candidate == index)
                .and_then(|ordinal| u32::try_from(ordinal).ok())
                .ok_or(ArtifactMaterialEncodingError::ForeignModuleValueCoordinate)?;
            payload.push(4);
            payload.extend_from_slice(&ordinal.to_le_bytes());
        }
    }
    Ok(())
}

fn encode_bs_flags(flags: BsFieldFlags) -> u8 {
    u8::from(flags.little) | (u8::from(flags.signed) << 1) | (u8::from(flags.native) << 2)
}

fn encode_register(bytes: &mut Vec<u8>, register: Register) {
    let (kind, index) = match register {
        Register::X(index) => (1, index),
        Register::Y(index) => (2, index),
    };
    bytes.push(kind);
    bytes.extend_from_slice(&index.to_le_bytes());
}

fn encode_utf_command(bytes: &mut Vec<u8>, tag: u8, live: u32, flags: BsFieldFlags, dst: Register) {
    bytes.push(tag);
    bytes.extend_from_slice(&live.to_le_bytes());
    bytes.push(encode_bs_flags(flags));
    encode_register(bytes, dst);
}

fn encode_term(
    kind: ArtifactMaterialKind,
    value: &Term,
) -> Result<Vec<u8>, ArtifactMaterialEncodingError> {
    validate_material_term(value).map_err(|failure| match failure {
        MaterialTermRejection::NonCanonical => {
            ArtifactMaterialEncodingError::NonCanonicalTermEtf { kind }
        }
        MaterialTermRejection::HistoricalMap => {
            ArtifactMaterialEncodingError::HistoricalMapCanonicalityUnavailable { kind }
        }
        MaterialTermRejection::ScratchAllocation => {
            ArtifactMaterialEncodingError::CanonicalityScratchAllocation { kind }
        }
    })?;
    Ok(erly_etf::encode_with_prefix(value))
}

#[cfg(test)]
mod tests {
    use dreamvm_bif_erlang::BifTable;
    use dreamvm_ir::{
        BsFieldFlags, BsMatchCommand, DreamModule, LabelOffsets, ModuleValue,
        PortableModuleAtomImage, Register, lower,
    };
    use dreamvm_loader::parse_beam;
    use dreamvm_native_code::{ArtifactMaterial, ArtifactMaterialKind};
    use erly_etf::Term;

    use crate::context::{MaterialOperand, MaterializationStore};

    use super::{
        ArtifactMaterialEncodingError, DecodedArtifactMaterial, DecodedArtifactModuleValue,
        DecodedArtifactOperand, MATERIAL_ENCODING_VERSION, MATERIAL_HEADER_LEN, MATERIAL_MAGIC,
        SerializedArtifactMaterial, StaticArtifactMaterialDecodeError,
        decode_static_artifact_material,
    };

    fn take<const N: usize>(bytes: &[u8], cursor: &mut usize) -> [u8; N] {
        let value = bytes[*cursor..*cursor + N]
            .try_into()
            .expect("canonical field width");
        *cursor += N;
        value
    }

    fn empty_module() -> DreamModule {
        let identity: erly_symbols::Atom = "artifact_material".parse().expect("module atom");
        let atoms = PortableModuleAtomImage::deduplicated([identity.clone()])
            .expect("one module atom image");
        let module = atoms.locus_of(&identity).expect("module atom locus");
        DreamModule::with_defaults(atoms, module, Vec::new(), Vec::new(), LabelOffsets::new())
    }

    fn fixture_module(name: &str) -> DreamModule {
        let bif_table = BifTable::new();
        let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed fixture must parse");
        lower(&repr, &bif_table).expect("committed fixture must lower")
    }

    fn take_u8(bytes: &[u8], cursor: &mut usize) -> u8 {
        take::<1>(bytes, cursor)[0]
    }

    fn take_u16(bytes: &[u8], cursor: &mut usize) -> u16 {
        u16::from_le_bytes(take(bytes, cursor))
    }

    fn take_u32(bytes: &[u8], cursor: &mut usize) -> u32 {
        u32::from_le_bytes(take(bytes, cursor))
    }

    fn take_u64(bytes: &[u8], cursor: &mut usize) -> u64 {
        u64::from_le_bytes(take(bytes, cursor))
    }

    fn take_i64(bytes: &[u8], cursor: &mut usize) -> i64 {
        i64::from_le_bytes(take(bytes, cursor))
    }

    #[test]
    fn literal_blob_has_canonical_typed_envelope_and_etf_payload() {
        let value = Term::Tuple(vec![Term::SmallInteger(7), Term::SmallInteger(255)]);
        let material =
            SerializedArtifactMaterial::literal_etf(&value).expect("portable literal ETF");
        let bytes = material.bytes();

        assert_eq!(&bytes[..8], MATERIAL_MAGIC);
        assert_eq!(
            u16::from_le_bytes(bytes[8..10].try_into().unwrap()),
            MATERIAL_ENCODING_VERSION
        );
        assert_eq!(bytes[10], ArtifactMaterialKind::LiteralEtf as u8);
        assert_eq!(bytes[11], 0);
        assert_eq!(
            u64::from_le_bytes(bytes[12..20].try_into().unwrap()),
            (bytes.len() - MATERIAL_HEADER_LEN) as u64
        );
        assert_eq!(
            erly_etf::decode_with_prefix(&bytes[MATERIAL_HEADER_LEN..])
                .expect("canonical ETF payload"),
            value
        );
        material
            .identity()
            .validate_bytes(bytes)
            .expect("identity covers the complete typed blob");
        assert_eq!(
            decode_static_artifact_material(material.identity(), bytes)
                .expect("literal material decodes"),
            DecodedArtifactMaterial::Literal(value)
        );
    }

    #[test]
    fn select_cases_preserve_dense_etf_keys_and_exact_labels() {
        let cases = vec![
            (Term::SmallInteger(7), 14),
            (
                Term::Tuple(vec![Term::SmallInteger(1), Term::SmallInteger(2)]),
                22,
            ),
        ];
        let material =
            SerializedArtifactMaterial::select_cases(&cases).expect("portable select cases");
        let bytes = material.bytes();

        assert_eq!(bytes[10], ArtifactMaterialKind::SelectCases as u8);
        let mut cursor = MATERIAL_HEADER_LEN;
        assert_eq!(
            u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap()),
            cases.len() as u32
        );
        cursor += 4;
        for (expected_value, expected_label) in &cases {
            let etf_len =
                u64::from_le_bytes(bytes[cursor..cursor + 8].try_into().unwrap()) as usize;
            cursor += 8;
            assert_eq!(
                erly_etf::decode_with_prefix(&bytes[cursor..cursor + etf_len])
                    .expect("case key ETF"),
                *expected_value
            );
            cursor += etf_len;
            assert_eq!(
                u32::from_le_bytes(bytes[cursor..cursor + 4].try_into().unwrap()),
                *expected_label
            );
            cursor += 4;
        }
        assert_eq!(cursor, bytes.len());
        material
            .identity()
            .validate_bytes(bytes)
            .expect("identity covers exact cases blob");
        assert_eq!(
            decode_static_artifact_material(material.identity(), bytes)
                .expect("select-case material decodes"),
            DecodedArtifactMaterial::SelectCases(cases)
        );
    }

    #[test]
    fn portable_module_coordinates_round_trip_without_value_snapshots() {
        let module = fixture_module("bignum_literal");
        let image = module
            .literal_image
            .indices()
            .next()
            .expect("bignum fixture has one compound image value");
        let atom = module.name;

        let coordinate =
            SerializedArtifactMaterial::module_value_coordinate(&module, ModuleValue::Image(image))
                .expect("exact module coordinate serializes");
        assert_eq!(
            decode_static_artifact_material(coordinate.identity(), coordinate.bytes())
                .expect("coordinate material decodes"),
            DecodedArtifactMaterial::ModuleValueCoordinate(0)
        );

        let cases = SerializedArtifactMaterial::module_select_cases(
            &module,
            &[
                (ModuleValue::Small(-7), 11),
                (ModuleValue::Atom(atom), 13),
                (ModuleValue::Nil, 17),
                (ModuleValue::Image(image), 19),
            ],
        )
        .expect("portable module cases serialize");
        assert_eq!(
            decode_static_artifact_material(cases.identity(), cases.bytes())
                .expect("portable module cases decode"),
            DecodedArtifactMaterial::ModuleSelectCases(vec![
                (DecodedArtifactModuleValue::Small(-7), 11),
                (DecodedArtifactModuleValue::Atom(0), 13),
                (DecodedArtifactModuleValue::Nil, 17),
                (DecodedArtifactModuleValue::Image(0), 19),
            ])
        );
    }

    #[test]
    fn portable_module_material_rejects_foreign_and_unknown_coordinates() {
        let module = fixture_module("bignum_literal");
        let foreign_module = fixture_module("bignum_literal");
        let foreign = foreign_module
            .literal_image
            .indices()
            .next()
            .expect("foreign fixture has one compound image value");
        assert!(matches!(
            SerializedArtifactMaterial::module_value_coordinate(
                &module,
                ModuleValue::Image(foreign)
            ),
            Err(super::ArtifactMaterialEncodingError::ForeignModuleValueCoordinate)
        ));

        let image = module
            .literal_image
            .indices()
            .next()
            .expect("bignum fixture has one compound image value");
        let material = SerializedArtifactMaterial::module_select_cases(
            &module,
            &[(ModuleValue::Image(image), 23)],
        )
        .expect("valid module case serializes");
        let mut malformed = material.bytes().to_vec();
        malformed[MATERIAL_HEADER_LEN + 4] = u8::MAX;
        let expected =
            ArtifactMaterial::from_bytes(ArtifactMaterialKind::ModuleSelectCases, &malformed);
        assert!(matches!(
            decode_static_artifact_material(expected, &malformed),
            Err(StaticArtifactMaterialDecodeError::UnknownModuleValueTag(
                u8::MAX
            ))
        ));
    }

    #[test]
    fn operand_encoding_preserves_immediates_and_literal_ordinals() {
        let mut store = MaterializationStore::default();
        let literal = store.pin_literal(Term::SmallInteger(99));
        store.pin_encodings(vec![
            MaterialOperand::immediate(u64::MAX),
            MaterialOperand::literal(literal),
        ]);
        let materials = store
            .serialize_artifact_materials(&empty_module())
            .expect("valid operand material references");
        let material = &materials[1];
        let bytes = material.bytes();

        assert_eq!(bytes[10], ArtifactMaterialKind::OperandEncoding as u8);
        let payload = &bytes[MATERIAL_HEADER_LEN..];
        assert_eq!(u32::from_le_bytes(payload[..4].try_into().unwrap()), 2);
        assert_eq!(payload[4], 1);
        assert_eq!(
            u64::from_le_bytes(payload[5..13].try_into().unwrap()),
            u64::MAX
        );
        assert_eq!(payload[13], 2);
        assert_eq!(u32::from_le_bytes(payload[14..18].try_into().unwrap()), 0);
        assert_eq!(payload.len(), 18);
        material
            .identity()
            .validate_bytes(bytes)
            .expect("identity covers exact operand blob");
        assert_eq!(
            decode_static_artifact_material(material.identity(), bytes)
                .expect("operand material decodes"),
            DecodedArtifactMaterial::OperandEncoding(vec![
                DecodedArtifactOperand::Immediate(u64::MAX),
                DecodedArtifactOperand::Literal(0),
            ])
        );
    }

    #[test]
    fn operand_encoding_rejects_a_reference_to_nonliteral_material() {
        let mut store = MaterializationStore::default();
        let cases = store.pin_cases(vec![(Term::SmallInteger(1), 2)]);
        store.pin_encodings(vec![MaterialOperand::literal(cases)]);

        assert!(matches!(
            store.serialize_artifact_materials(&empty_module()),
            Err((
                1,
                super::ArtifactMaterialEncodingError::InvalidLiteralReference { ordinal: 0 }
            ))
        ));
    }

    #[test]
    fn bit_syntax_encoding_covers_every_typed_command_shape() {
        let flags = BsFieldFlags {
            little: true,
            signed: true,
            native: false,
        };
        let commands = vec![
            BsMatchCommand::NeverMatches,
            BsMatchCommand::EnsureAtLeast { size: 9, unit: 8 },
            BsMatchCommand::EnsureExactly { stride: 17 },
            BsMatchCommand::Integer {
                live: 2,
                flags,
                size: 3,
                unit: 4,
                dst: Register::X(5),
            },
            BsMatchCommand::Binary {
                live: 6,
                flags,
                size: Some(7),
                unit: 8,
                dst: Register::Y(9),
            },
            BsMatchCommand::Binary {
                live: 10,
                flags,
                size: None,
                unit: 11,
                dst: Register::X(12),
            },
            BsMatchCommand::Eq {
                bits: 13,
                value: -14,
            },
            BsMatchCommand::Skip { stride: 15 },
            BsMatchCommand::GetTail {
                live: 16,
                unit: 17,
                dst: Register::Y(18),
            },
            BsMatchCommand::Utf8 {
                live: 19,
                flags,
                dst: Register::X(20),
            },
            BsMatchCommand::Utf16 {
                live: 21,
                flags,
                dst: Register::Y(22),
            },
            BsMatchCommand::Utf32 {
                live: 23,
                flags,
                dst: Register::X(24),
            },
        ];
        let material = SerializedArtifactMaterial::bit_syntax_commands(&commands)
            .expect("all typed bit-syntax commands are representable");
        let bytes = material.bytes();
        let payload = &bytes[MATERIAL_HEADER_LEN..];

        assert_eq!(bytes[10], ArtifactMaterialKind::BitSyntaxCommands as u8);
        let mut cursor = 0;
        assert_eq!(take_u32(payload, &mut cursor), commands.len() as u32);

        assert_eq!(take_u8(payload, &mut cursor), 11);

        assert_eq!(take_u8(payload, &mut cursor), 1);
        assert_eq!(take_u64(payload, &mut cursor), 9);
        assert_eq!(take_u32(payload, &mut cursor), 8);

        assert_eq!(take_u8(payload, &mut cursor), 2);
        assert_eq!(take_u64(payload, &mut cursor), 17);

        assert_eq!(take_u8(payload, &mut cursor), 3);
        assert_eq!(take_u32(payload, &mut cursor), 2);
        assert_eq!(take_u8(payload, &mut cursor), 0b011);
        assert_eq!(take_u64(payload, &mut cursor), 3);
        assert_eq!(take_u32(payload, &mut cursor), 4);
        assert_eq!(take_u8(payload, &mut cursor), 1);
        assert_eq!(take_u16(payload, &mut cursor), 5);

        assert_eq!(take_u8(payload, &mut cursor), 4);
        assert_eq!(take_u32(payload, &mut cursor), 6);
        assert_eq!(take_u8(payload, &mut cursor), 0b011);
        assert_eq!(take_u8(payload, &mut cursor), 1);
        assert_eq!(take_u64(payload, &mut cursor), 7);
        assert_eq!(take_u32(payload, &mut cursor), 8);
        assert_eq!(take_u8(payload, &mut cursor), 2);
        assert_eq!(take_u16(payload, &mut cursor), 9);

        assert_eq!(take_u8(payload, &mut cursor), 4);
        assert_eq!(take_u32(payload, &mut cursor), 10);
        assert_eq!(take_u8(payload, &mut cursor), 0b011);
        assert_eq!(take_u8(payload, &mut cursor), 0);
        assert_eq!(take_u32(payload, &mut cursor), 11);
        assert_eq!(take_u8(payload, &mut cursor), 1);
        assert_eq!(take_u16(payload, &mut cursor), 12);

        assert_eq!(take_u8(payload, &mut cursor), 5);
        assert_eq!(take_u64(payload, &mut cursor), 13);
        assert_eq!(take_i64(payload, &mut cursor), -14);

        assert_eq!(take_u8(payload, &mut cursor), 6);
        assert_eq!(take_u64(payload, &mut cursor), 15);

        assert_eq!(take_u8(payload, &mut cursor), 7);
        assert_eq!(take_u32(payload, &mut cursor), 16);
        assert_eq!(take_u32(payload, &mut cursor), 17);
        assert_eq!(take_u8(payload, &mut cursor), 2);
        assert_eq!(take_u16(payload, &mut cursor), 18);

        for (tag, live, register_tag, register) in
            [(8, 19_u32, 1, 20_u16), (9, 21, 2, 22), (10, 23, 1, 24)]
        {
            assert_eq!(take_u8(payload, &mut cursor), tag);
            assert_eq!(take_u32(payload, &mut cursor), live);
            assert_eq!(take_u8(payload, &mut cursor), 0b011);
            assert_eq!(take_u8(payload, &mut cursor), register_tag);
            assert_eq!(take_u16(payload, &mut cursor), register);
        }
        assert_eq!(cursor, payload.len());
        material
            .identity()
            .validate_bytes(bytes)
            .expect("identity covers exact bit-syntax blob");
        assert_eq!(
            decode_static_artifact_material(material.identity(), bytes)
                .expect("bit-syntax material decodes"),
            DecodedArtifactMaterial::BitSyntaxCommands(commands)
        );
    }

    fn reidentify(
        kind: ArtifactMaterialKind,
        bytes: &[u8],
    ) -> dreamvm_native_code::ArtifactMaterial {
        dreamvm_native_code::ArtifactMaterial::from_bytes(kind, bytes)
    }

    #[test]
    fn material_decoder_rejects_noncanonical_envelopes_and_payloads() {
        let material = SerializedArtifactMaterial::literal_etf(&Term::SmallInteger(7))
            .expect("portable literal");

        let mut damaged = material.bytes().to_vec();
        damaged[0] = b'X';
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::InvalidMagic)
        ));

        let mut damaged = material.bytes().to_vec();
        damaged[8..10].copy_from_slice(&1_u16.to_le_bytes());
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::UnsupportedVersion(1))
        ));

        let mut damaged = material.bytes().to_vec();
        damaged[10] = ArtifactMaterialKind::SelectCases as u8;
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::KindMismatch {
                expected: ArtifactMaterialKind::LiteralEtf,
                actual
            }) if actual == ArtifactMaterialKind::SelectCases as u8
        ));

        let mut damaged = material.bytes().to_vec();
        damaged[11] = 1;
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::NonzeroFlags(1))
        ));

        let mut damaged = material.bytes().to_vec();
        damaged[12..20].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::PayloadLengthMismatch { .. })
                | Err(StaticArtifactMaterialDecodeError::HostSize { .. })
        ));

        let mut damaged = material.bytes().to_vec();
        damaged.push(0);
        let payload_len = u64::try_from(damaged.len() - MATERIAL_HEADER_LEN).unwrap();
        damaged[12..20].copy_from_slice(&payload_len.to_le_bytes());
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::TrailingTermBytes {
                consumed: 3,
                encoded: 4,
                ..
            })
        ));

        let mut alternate_integer = material.bytes()[..MATERIAL_HEADER_LEN].to_vec();
        alternate_integer.extend_from_slice(&[131, 98, 0, 0, 0, 7]);
        alternate_integer[12..20].copy_from_slice(&6_u64.to_le_bytes());
        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::LiteralEtf, &alternate_integer),
                &alternate_integer
            ),
            Err(StaticArtifactMaterialDecodeError::NonCanonicalTermEtf {
                kind: ArtifactMaterialKind::LiteralEtf
            })
        ));

        let segmented = Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::List {
                elements: vec![Term::SmallInteger(2)],
                tail: Box::new(Term::Nil),
            }),
        };
        assert!(matches!(
            SerializedArtifactMaterial::literal_etf(&segmented),
            Err(ArtifactMaterialEncodingError::NonCanonicalTermEtf { .. })
        ));
        let segmented = SerializedArtifactMaterial::from_payload(
            ArtifactMaterialKind::LiteralEtf,
            &erly_etf::encode_with_prefix(&segmented),
        );
        assert!(matches!(
            decode_static_artifact_material(segmented.identity(), segmented.bytes()),
            Err(StaticArtifactMaterialDecodeError::NonCanonicalTermEtf { .. })
        ));

        let pair_a = (Term::SmallInteger(1), Term::SmallInteger(11));
        let pair_b = (Term::SmallInteger(2), Term::SmallInteger(22));
        let nested_duplicate = Term::Map(vec![
            (
                Term::Map(vec![pair_a.clone(), pair_b.clone()]),
                Term::SmallInteger(3),
            ),
            (Term::Map(vec![pair_b, pair_a]), Term::SmallInteger(4)),
        ]);
        // The shared structural decoder admits these differently ordered keys.
        // Passive material inspection must report the unavailable historical
        // map canonicality rather than assign a new canonical byte identity.
        assert!(matches!(
            SerializedArtifactMaterial::literal_etf(&nested_duplicate),
            Err(ArtifactMaterialEncodingError::HistoricalMapCanonicalityUnavailable { .. })
        ));
        assert!(matches!(
            SerializedArtifactMaterial::select_cases(&[(nested_duplicate.clone(), 1)]),
            Err(ArtifactMaterialEncodingError::HistoricalMapCanonicalityUnavailable { .. })
        ));
        let nested_duplicate = SerializedArtifactMaterial::from_payload(
            ArtifactMaterialKind::LiteralEtf,
            &erly_etf::encode_with_prefix(&nested_duplicate),
        );
        assert!(matches!(
            decode_static_artifact_material(nested_duplicate.identity(), nested_duplicate.bytes()),
            Err(StaticArtifactMaterialDecodeError::HistoricalMapCanonicalityUnavailable { .. })
        ));
    }

    #[test]
    fn material_decoder_rejects_large_truncated_counts_without_preallocation() {
        let material = SerializedArtifactMaterial::operand_encoding(&[])
            .expect("empty operand material is canonical");
        let mut damaged = material.bytes().to_vec();
        damaged[MATERIAL_HEADER_LEN..].copy_from_slice(&u32::MAX.to_le_bytes());

        assert!(matches!(
            decode_static_artifact_material(
                reidentify(ArtifactMaterialKind::OperandEncoding, &damaged),
                &damaged
            ),
            Err(StaticArtifactMaterialDecodeError::Truncated)
        ));
    }
}
