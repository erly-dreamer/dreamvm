use crate::wire::{BoundedLenError, LeReader, LeWriter};
use crate::{
    AbiKind, AbiLayout, AbiRequirement, AbiVersion, ArtifactEntryOrdinal, Fingerprint,
    NativeFunctionIdentity, NativeFunctionRole, PersistentArtifactKey,
};

use super::model::{
    ARTIFACT_MANIFEST_ENCODING_VERSION, ArtifactAbiRequirements, ArtifactCallConvention,
    ArtifactDefinition, ArtifactDefinitionLinkage, ArtifactManifest, ArtifactManifestDecodeLimits,
    ArtifactManifestError, ArtifactMaterial, ArtifactMaterialKind, ArtifactObjectIdentity,
    ArtifactRelocation, ArtifactRelocationEncoding, ArtifactRelocationKind,
};

const ARTIFACT_MANIFEST_MAGIC: &[u8; 8] = b"DREAMAMF";

pub(crate) fn encode_manifest(manifest: &ArtifactManifest, key: &[u8]) -> Vec<u8> {
    let mut encoder = ManifestEncoder::default();
    encoder.fixed(ARTIFACT_MANIFEST_MAGIC);
    encoder.u32(ARTIFACT_MANIFEST_ENCODING_VERSION);
    encoder.u32(0);
    encoder.bytes(key);
    encoder.u64(manifest.object.byte_len);
    encoder.fixed(manifest.object.sha256.as_bytes());
    encoder.abi_requirement(manifest.abi.runtime_ctx);
    encoder.abi_requirement(manifest.abi.code_ctx);
    encoder.abi_requirement(manifest.abi.native_frame);
    encoder.u16(manifest.abi.helper_catalog.major());
    encoder.u16(manifest.abi.helper_catalog.minor());
    encoder.u32(manifest.abi.helper_count);

    encoder.u64(manifest.definitions.len() as u64);
    for definition in &manifest.definitions {
        encoder.definition(definition);
    }
    encoder.u64(manifest.rejected_entries.len() as u64);
    for &entry in &manifest.rejected_entries {
        encoder.u32(entry);
    }
    encoder.u64(0);
    encoder.u64(manifest.relocations.len() as u64);
    for relocation in &manifest.relocations {
        encoder.relocation(*relocation);
    }
    encoder.into_inner()
}

pub(crate) fn decode_manifest(
    bytes: &[u8],
    limits: ArtifactManifestDecodeLimits,
) -> Result<ArtifactManifest, ArtifactManifestError> {
    if bytes.len() > limits.max_manifest_bytes {
        return Err(ArtifactManifestError::Limit {
            what: "artifact manifest bytes",
            actual: bytes.len() as u64,
            limit: limits.max_manifest_bytes,
        });
    }
    let mut decoder = ManifestDecoder::new(bytes, limits);
    if decoder.take(ARTIFACT_MANIFEST_MAGIC.len())? != ARTIFACT_MANIFEST_MAGIC {
        return Err(ArtifactManifestError::InvalidMagic);
    }
    let version = decoder.u32()?;
    if version != ARTIFACT_MANIFEST_ENCODING_VERSION {
        return Err(ArtifactManifestError::UnsupportedVersion(version));
    }
    let flags = decoder.u32()?;
    if flags != 0 {
        return Err(ArtifactManifestError::HeaderFlags(flags));
    }

    let key_len = decoder.bounded_len("persistent artifact key bytes", 16 * 1024 * 1024)?;
    let key = PersistentArtifactKey::decode_canonical(decoder.take(key_len)?)?;
    let object = ArtifactObjectIdentity::new(decoder.u64()?, Fingerprint::new(decoder.array()?));
    let abi = ArtifactAbiRequirements::new(
        decoder.abi_requirement()?,
        decoder.abi_requirement()?,
        decoder.abi_requirement()?,
        AbiVersion::new(decoder.u16()?, decoder.u16()?),
        decoder.u32()?,
    );

    let definition_count = decoder.bounded_len("artifact definitions", limits.max_definitions)?;
    let mut definitions = Vec::new();
    let mut previous_definition = None;
    for _ in 0..definition_count {
        let definition = decoder.definition()?;
        if previous_definition.is_some_and(|previous| previous >= definition.identity) {
            return Err(ArtifactManifestError::NonCanonicalOrder(
                "artifact definitions",
            ));
        }
        previous_definition = Some(definition.identity);
        definitions.push(definition);
    }

    let rejected_count = decoder.bounded_len("rejected entries", limits.max_rejected_entries)?;
    let mut rejected_entries = Vec::new();
    for _ in 0..rejected_count {
        let entry = decoder.u32()?;
        if rejected_entries
            .last()
            .is_some_and(|previous| previous >= &entry)
        {
            return Err(ArtifactManifestError::NonCanonicalOrder("rejected entries"));
        }
        rejected_entries.push(entry);
    }

    let external_imports = decoder.u64()?;
    if external_imports != 0 {
        return Err(ArtifactManifestError::ExternalImportsUnsupported {
            actual: external_imports,
        });
    }

    let relocation_count = decoder.bounded_len("artifact relocations", limits.max_relocations)?;
    let mut relocations = Vec::new();
    for _ in 0..relocation_count {
        let relocation = decoder.relocation()?;
        if relocations
            .last()
            .is_some_and(|previous| previous >= &relocation)
        {
            return Err(ArtifactManifestError::NonCanonicalOrder(
                "artifact relocations",
            ));
        }
        relocations.push(relocation);
    }
    if decoder.remaining() != 0 {
        return Err(ArtifactManifestError::TrailingBytes(decoder.remaining()));
    }

    let manifest = ArtifactManifest {
        key,
        object,
        abi,
        definitions,
        rejected_entries,
        relocations,
    };
    manifest.validate()?;
    debug_assert_eq!(manifest.canonical_bytes(), bytes);
    Ok(manifest)
}

#[derive(Default)]
struct ManifestEncoder(LeWriter);

impl ManifestEncoder {
    fn into_inner(self) -> Vec<u8> {
        self.0.into_inner()
    }

    fn fixed(&mut self, bytes: &[u8]) {
        self.0.fixed(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.u8(value);
    }

    fn u16(&mut self, value: u16) {
        self.0.u16(value);
    }

    fn u32(&mut self, value: u32) {
        self.0.u32(value);
    }

    fn u64(&mut self, value: u64) {
        self.0.u64(value);
    }

    fn i64(&mut self, value: i64) {
        self.0.i64(value);
    }

    fn bytes(&mut self, value: &[u8]) {
        self.0.bytes(value);
    }

    fn function(&mut self, value: NativeFunctionIdentity) {
        self.u32(value.entry_label());
        self.u8(value.role().code());
    }

    fn abi_requirement(&mut self, value: AbiRequirement) {
        self.u32(value.kind.get());
        self.u16(value.minimum_version.major());
        self.u16(value.minimum_version.minor());
        self.u32(value.minimum_layout.size());
        self.u32(value.minimum_layout.align());
    }

    fn definition(&mut self, value: &ArtifactDefinition) {
        self.function(value.identity);
        self.u8(value.linkage as u8);
        self.u8(value.calling_convention as u8);
        match value.entry_ordinal {
            Some(ordinal) => {
                self.u8(1);
                self.u32(ordinal.get());
            }
            None => self.u8(0),
        }
        self.u64(value.code_size);
        self.u64(value.local_contexts.len() as u64);
        for &target in &value.local_contexts {
            self.function(target);
        }
        self.u64(value.materials.len() as u64);
        for material in &value.materials {
            self.u8(material.kind as u8);
            self.u64(material.byte_len);
            self.fixed(material.sha256.as_bytes());
        }
    }

    fn relocation(&mut self, value: ArtifactRelocation) {
        self.function(value.source);
        self.u64(value.offset);
        self.function(value.target);
        self.u8(value.kind as u8);
        self.u8(value.encoding as u8);
        self.u8(value.size_bits);
        self.u8(0);
        self.i64(value.addend);
    }
}

struct ManifestDecoder<'a> {
    reader: LeReader<'a>,
    limits: ArtifactManifestDecodeLimits,
}

impl<'a> ManifestDecoder<'a> {
    const fn new(bytes: &'a [u8], limits: ArtifactManifestDecodeLimits) -> Self {
        Self {
            reader: LeReader::new(bytes),
            limits,
        }
    }

    fn remaining(&self) -> usize {
        self.reader.remaining()
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ArtifactManifestError> {
        Ok(self.reader.take(len)?)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ArtifactManifestError> {
        Ok(self.reader.array()?)
    }

    fn u8(&mut self) -> Result<u8, ArtifactManifestError> {
        Ok(self.reader.u8()?)
    }

    fn u16(&mut self) -> Result<u16, ArtifactManifestError> {
        Ok(self.reader.u16()?)
    }

    fn u32(&mut self) -> Result<u32, ArtifactManifestError> {
        Ok(self.reader.u32()?)
    }

    fn u64(&mut self) -> Result<u64, ArtifactManifestError> {
        Ok(self.reader.u64()?)
    }

    fn i64(&mut self) -> Result<i64, ArtifactManifestError> {
        Ok(self.reader.i64()?)
    }

    fn bounded_len(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, ArtifactManifestError> {
        Ok(self.reader.bounded_len(what, limit)?)
    }

    fn abi_requirement(&mut self) -> Result<AbiRequirement, ArtifactManifestError> {
        Ok(AbiRequirement {
            kind: AbiKind::new(self.u32()?),
            minimum_version: AbiVersion::new(self.u16()?, self.u16()?),
            minimum_layout: AbiLayout::new(self.u32()?, self.u32()?),
        })
    }

    fn function(&mut self) -> Result<NativeFunctionIdentity, ArtifactManifestError> {
        let entry_label = self.u32()?;
        let tag = self.u8()?;
        let role = NativeFunctionRole::from_code(tag).ok_or(ArtifactManifestError::UnknownTag {
            kind: "native function role",
            tag,
        })?;
        Ok(NativeFunctionIdentity::new(entry_label, role))
    }

    fn definition(&mut self) -> Result<ArtifactDefinition, ArtifactManifestError> {
        let identity = self.function()?;
        let linkage = match self.u8()? {
            1 => ArtifactDefinitionLinkage::CatalogEntry,
            2 => ArtifactDefinitionLinkage::InternalBody,
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "artifact definition linkage",
                    tag,
                });
            }
        };
        let calling_convention = match self.u8()? {
            1 => ArtifactCallConvention::SystemV,
            2 => ArtifactCallConvention::Tail,
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "artifact calling convention",
                    tag,
                });
            }
        };
        let entry_ordinal = match self.u8()? {
            0 => None,
            1 => Some(ArtifactEntryOrdinal::new(self.u32()?)),
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "artifact entry ordinal presence",
                    tag,
                });
            }
        };
        let code_size = self.u64()?;
        let local_count = self.bounded_len(
            "definition local bindings",
            self.limits.max_local_bindings_per_definition,
        )?;
        let mut local_contexts = Vec::new();
        for _ in 0..local_count {
            local_contexts.push(self.function()?);
        }
        let material_count = self.bounded_len(
            "definition materials",
            self.limits.max_materials_per_definition,
        )?;
        let mut materials = Vec::new();
        for _ in 0..material_count {
            let kind = match self.u8()? {
                1 => ArtifactMaterialKind::LiteralEtf,
                2 => ArtifactMaterialKind::SelectCases,
                3 => ArtifactMaterialKind::OperandEncoding,
                4 => ArtifactMaterialKind::BitSyntaxCommands,
                5 => ArtifactMaterialKind::ModuleValueCoordinate,
                6 => ArtifactMaterialKind::ModuleSelectCases,
                tag => {
                    return Err(ArtifactManifestError::UnknownTag {
                        kind: "artifact material",
                        tag,
                    });
                }
            };
            let byte_len = self.u64()?;
            if byte_len > self.limits.max_material_blob_bytes as u64 {
                return Err(ArtifactManifestError::Limit {
                    what: "artifact material bytes",
                    actual: byte_len,
                    limit: self.limits.max_material_blob_bytes,
                });
            }
            materials.push(ArtifactMaterial::new(
                kind,
                byte_len,
                Fingerprint::new(self.array()?),
            ));
        }
        Ok(ArtifactDefinition {
            identity,
            linkage,
            calling_convention,
            entry_ordinal,
            code_size,
            local_contexts,
            materials,
        })
    }

    fn relocation(&mut self) -> Result<ArtifactRelocation, ArtifactManifestError> {
        let source = self.function()?;
        let offset = self.u64()?;
        let target = self.function()?;
        let kind = match self.u8()? {
            1 => ArtifactRelocationKind::Absolute,
            2 => ArtifactRelocationKind::Relative,
            3 => ArtifactRelocationKind::GotRelative,
            4 => ArtifactRelocationKind::PltRelative,
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "artifact relocation kind",
                    tag,
                });
            }
        };
        let encoding = match self.u8()? {
            1 => ArtifactRelocationEncoding::Generic,
            2 => ArtifactRelocationEncoding::X86Branch,
            3 => ArtifactRelocationEncoding::X86RipRelative,
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "artifact relocation encoding",
                    tag,
                });
            }
        };
        let size_bits = self.u8()?;
        let reserved = self.u8()?;
        if reserved != 0 {
            return Err(ArtifactManifestError::Reserved {
                what: "artifact relocation",
                actual: reserved,
            });
        }
        let addend = self.i64()?;
        Ok(ArtifactRelocation::new(
            source, offset, target, kind, encoding, size_bits, addend,
        ))
    }
}

impl From<BoundedLenError> for ArtifactManifestError {
    fn from(value: BoundedLenError) -> Self {
        match value {
            BoundedLenError::Truncated => Self::Truncated,
            BoundedLenError::Limit {
                what,
                actual,
                limit,
            } => Self::Limit {
                what,
                actual,
                limit,
            },
            BoundedLenError::HostSize(what) => Self::HostSize(what),
        }
    }
}
