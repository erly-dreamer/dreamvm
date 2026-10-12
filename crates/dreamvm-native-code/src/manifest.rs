//! Deterministic manifest for one exact per-module native object.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use sha2::{Digest, Sha256};

use crate::{
    AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion, ArtifactEntryOrdinal,
    ArtifactFunctionSymbol, ArtifactKeyDecodeError, ArtifactKeyDigest, Fingerprint,
    HELPER_CATALOG_VERSION, NativeFunctionIdentity, NativeFunctionRole, NativeHelper,
    PersistentArtifactKey,
};

/// Exact encoding accepted by [`ArtifactManifest::decode`].
pub const ARTIFACT_MANIFEST_ENCODING_VERSION: u32 = 1;

/// Version of deterministic object symbols for serialized material blobs.
pub const ARTIFACT_MATERIAL_SYMBOL_ENCODING_VERSION: u8 = 1;

const ARTIFACT_MANIFEST_MAGIC: &[u8; 8] = b"DREAMAMF";

/// Hard correctness bounds for one decoded artifact manifest.
///
/// Collection counts are checked against these bounds, but the decoder grows
/// storage only after each complete record is present. A truncated input cannot
/// force allocation for its full untrusted declared count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactManifestDecodeLimits {
    /// Maximum complete manifest size.
    pub max_manifest_bytes: usize,
    /// Maximum native definitions.
    pub max_definitions: usize,
    /// Maximum local-context edges in one definition.
    pub max_local_bindings_per_definition: usize,
    /// Maximum material records in one definition.
    pub max_materials_per_definition: usize,
    /// Maximum serialized bytes named by one material record.
    pub max_material_blob_bytes: usize,
    /// Maximum rejected BEAM entry labels.
    pub max_rejected_entries: usize,
    /// Maximum internal relocation records.
    pub max_relocations: usize,
}

impl Default for ArtifactManifestDecodeLimits {
    fn default() -> Self {
        Self {
            max_manifest_bytes: 128 * 1024 * 1024,
            max_definitions: 1_048_576,
            max_local_bindings_per_definition: 1_048_576,
            max_materials_per_definition: 16_777_216,
            max_material_blob_bytes: 128 * 1024 * 1024,
            max_rejected_entries: 1_048_576,
            max_relocations: 16_777_216,
        }
    }
}

/// Exact object-byte identity bound by a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactObjectIdentity {
    byte_len: u64,
    sha256: Fingerprint,
}

impl ArtifactObjectIdentity {
    /// Describe one finished relocatable object.
    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            byte_len: bytes.len() as u64,
            sha256: Fingerprint::new(Sha256::digest(bytes).into()),
        }
    }

    /// Construct an identity decoded from a trusted manifest producer.
    pub const fn new(byte_len: u64, sha256: Fingerprint) -> Self {
        Self { byte_len, sha256 }
    }

    /// Exact object size in bytes.
    pub const fn byte_len(self) -> u64 {
        self.byte_len
    }

    /// SHA-256 of the complete object byte stream.
    pub const fn sha256(self) -> Fingerprint {
        self.sha256
    }
}

/// Native runtime prefixes and helper table required by generated text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactAbiRequirements {
    runtime_ctx: AbiRequirement,
    code_ctx: AbiRequirement,
    native_frame: AbiRequirement,
    helper_catalog: AbiVersion,
    helper_count: u32,
}

impl ArtifactAbiRequirements {
    /// Construct the complete runtime binding requirements.
    pub const fn new(
        runtime_ctx: AbiRequirement,
        code_ctx: AbiRequirement,
        native_frame: AbiRequirement,
        helper_catalog: AbiVersion,
        helper_count: u32,
    ) -> Self {
        Self {
            runtime_ctx,
            code_ctx,
            native_frame,
            helper_catalog,
            helper_count,
        }
    }

    /// Required VM/scheduler-hook context prefix.
    pub const fn runtime_ctx(self) -> AbiRequirement {
        self.runtime_ctx
    }

    /// Required exact-generation code-context prefix.
    pub const fn code_ctx(self) -> AbiRequirement {
        self.code_ctx
    }

    /// Required call-scoped native-frame prefix.
    pub const fn native_frame(self) -> AbiRequirement {
        self.native_frame
    }

    /// Minimum compatible helper catalog.
    pub const fn helper_catalog(self) -> AbiVersion {
        self.helper_catalog
    }

    /// Dense helper entries required by generated code.
    pub const fn helper_count(self) -> u32 {
        self.helper_count
    }
}

/// Static-link visibility of one native definition.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactDefinitionLinkage {
    /// Callable BEAM entry retained for the static catalog.
    CatalogEntry = 1,
    /// Artifact-local implementation body.
    InternalBody = 2,
}

/// Calling convention used by one native definition.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactCallConvention {
    /// Target-default System V entry convention.
    SystemV = 1,
    /// Cranelift tail-call convention used by a recursion body.
    Tail = 2,
}

/// Canonical payload family for one runtime material table entry.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactMaterialKind {
    /// One versioned external-term-format literal.
    LiteralEtf = 1,
    /// Canonical select-case values and target labels.
    SelectCases = 2,
    /// Canonical immediate-or-literal operand vector.
    OperandEncoding = 3,
    /// Canonical bit-syntax match command vector.
    BitSyntaxCommands = 4,
    /// One module-image value coordinate, resolved by an exact activated owner.
    ModuleValueCoordinate = 5,
    /// Module-image select values and their exact BEAM labels.
    ModuleSelectCases = 6,
}

/// Exact serialized identity of one typed runtime material.
///
/// Material bytes live in the finished object, not inline in the manifest.
/// The emitter selects the canonical per-kind serialization and records its
/// exact size and SHA-256 here. Runtime binding verifies those bytes before
/// materializing the dense code-context table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactMaterial {
    kind: ArtifactMaterialKind,
    byte_len: u64,
    sha256: Fingerprint,
}

impl ArtifactMaterial {
    /// Describe one finished canonical material blob.
    pub fn from_bytes(kind: ArtifactMaterialKind, bytes: &[u8]) -> Self {
        Self {
            kind,
            byte_len: bytes.len() as u64,
            sha256: Fingerprint::new(Sha256::digest(bytes).into()),
        }
    }

    /// Construct an identity decoded from a trusted manifest producer.
    pub const fn new(kind: ArtifactMaterialKind, byte_len: u64, sha256: Fingerprint) -> Self {
        Self {
            kind,
            byte_len,
            sha256,
        }
    }

    /// Material payload family.
    pub const fn kind(&self) -> ArtifactMaterialKind {
        self.kind
    }

    /// Exact serialized blob size.
    pub const fn byte_len(self) -> u64 {
        self.byte_len
    }

    /// SHA-256 of the complete serialized blob.
    pub const fn sha256(self) -> Fingerprint {
        self.sha256
    }

    /// Derive the portable object symbol containing this serialized blob.
    ///
    /// The owning definition and dense ordinal locate the material reached
    /// through that definition's `CodeCtx`. The complete artifact digest keeps
    /// identical source labels from different module generations separate.
    pub fn linker_name(
        self,
        artifact: ArtifactKeyDigest,
        owner: NativeFunctionIdentity,
        ordinal: u32,
    ) -> String {
        let mut name = String::with_capacity(107);
        name.push_str("dream_aot_m");
        push_hex_byte(&mut name, ARTIFACT_MATERIAL_SYMBOL_ENCODING_VERSION);
        name.push_str("_a");
        for &byte in artifact.as_bytes() {
            push_hex_byte(&mut name, byte);
        }
        name.push_str("_e");
        name.push_str(&format!("{:08x}", owner.entry_label()));
        name.push_str("_r");
        push_hex_byte(&mut name, owner.role().code());
        name.push_str("_o");
        name.push_str(&format!("{ordinal:08x}"));
        name.push_str("_k");
        push_hex_byte(&mut name, self.kind as u8);
        name
    }

    /// Verify bytes before runtime materialization.
    ///
    /// # Errors
    ///
    /// Returns a typed size or digest mismatch.
    pub fn validate_bytes(self, bytes: &[u8]) -> Result<(), ArtifactManifestError> {
        let actual_len = bytes.len() as u64;
        if actual_len != self.byte_len {
            return Err(ArtifactManifestError::MaterialSizeMismatch {
                expected: self.byte_len,
                actual: actual_len,
            });
        }
        let actual = Fingerprint::new(Sha256::digest(bytes).into());
        if actual != self.sha256 {
            return Err(ArtifactManifestError::MaterialDigestMismatch {
                expected: self.sha256,
                actual,
            });
        }
        Ok(())
    }
}

fn push_hex_byte(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(byte >> 4)]));
    out.push(char::from(HEX[usize::from(byte & 0x0f)]));
}

/// One function emitted into the per-module object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDefinition {
    identity: NativeFunctionIdentity,
    linkage: ArtifactDefinitionLinkage,
    calling_convention: ArtifactCallConvention,
    entry_ordinal: Option<ArtifactEntryOrdinal>,
    code_size: u64,
    local_contexts: Vec<NativeFunctionIdentity>,
    materials: Vec<ArtifactMaterial>,
}

impl ArtifactDefinition {
    /// Construct one value-only definition record.
    ///
    /// Catalog ordinals are assigned by [`ArtifactManifest::try_new`] after
    /// definitions are sorted by stable identity.
    pub fn new(
        identity: NativeFunctionIdentity,
        linkage: ArtifactDefinitionLinkage,
        calling_convention: ArtifactCallConvention,
        code_size: u64,
        local_contexts: Vec<NativeFunctionIdentity>,
        materials: Vec<ArtifactMaterial>,
    ) -> Self {
        Self {
            identity,
            linkage,
            calling_convention,
            entry_ordinal: None,
            code_size,
            local_contexts,
            materials,
        }
    }

    /// Stable artifact-local definition identity.
    pub const fn identity(&self) -> NativeFunctionIdentity {
        self.identity
    }

    /// Deterministic linker symbol derived from the artifact digest.
    pub const fn symbol(&self, artifact: ArtifactKeyDigest) -> ArtifactFunctionSymbol {
        ArtifactFunctionSymbol::new(artifact, self.identity)
    }

    /// Static-link visibility.
    pub const fn linkage(&self) -> ArtifactDefinitionLinkage {
        self.linkage
    }

    /// Generated calling convention.
    pub const fn calling_convention(&self) -> ArtifactCallConvention {
        self.calling_convention
    }

    /// Dense static-catalog ordinal, or `None` for an internal body.
    pub const fn entry_ordinal(&self) -> Option<ArtifactEntryOrdinal> {
        self.entry_ordinal
    }

    /// Exact object symbol size.
    pub const fn code_size(&self) -> u64 {
        self.code_size
    }

    /// Dense local code-context targets in generated-code ordinal order.
    pub fn local_contexts(&self) -> &[NativeFunctionIdentity] {
        &self.local_contexts
    }

    /// Dense typed materials in generated-code ordinal order.
    pub fn materials(&self) -> &[ArtifactMaterial] {
        &self.materials
    }
}

/// Normalized object relocation kind.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactRelocationKind {
    /// Absolute target address.
    Absolute = 1,
    /// Program-counter-relative target.
    Relative = 2,
    /// Global-offset-table-relative target.
    GotRelative = 3,
    /// Procedure-linkage-table-relative target.
    PltRelative = 4,
}

/// Normalized machine encoding used by a relocation.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ArtifactRelocationEncoding {
    /// Generic target encoding.
    Generic = 1,
    /// x86 branch immediate.
    X86Branch = 2,
    /// x86 RIP-relative displacement.
    X86RipRelative = 3,
}

/// One validated relocation between definitions in the same artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactRelocation {
    source: NativeFunctionIdentity,
    offset: u64,
    target: NativeFunctionIdentity,
    kind: ArtifactRelocationKind,
    encoding: ArtifactRelocationEncoding,
    size_bits: u8,
    addend: i64,
}

impl ArtifactRelocation {
    /// Construct one normalized local relocation.
    pub const fn new(
        source: NativeFunctionIdentity,
        offset: u64,
        target: NativeFunctionIdentity,
        kind: ArtifactRelocationKind,
        encoding: ArtifactRelocationEncoding,
        size_bits: u8,
        addend: i64,
    ) -> Self {
        Self {
            source,
            offset,
            target,
            kind,
            encoding,
            size_bits,
            addend,
        }
    }

    /// Definition containing the relocation site.
    pub const fn source(self) -> NativeFunctionIdentity {
        self.source
    }

    /// Byte offset within the source definition.
    pub const fn offset(self) -> u64 {
        self.offset
    }

    /// Artifact-local target definition.
    pub const fn target(self) -> NativeFunctionIdentity {
        self.target
    }

    /// Normalized relocation kind.
    pub const fn kind(self) -> ArtifactRelocationKind {
        self.kind
    }

    /// Normalized machine encoding.
    pub const fn encoding(self) -> ArtifactRelocationEncoding {
        self.encoding
    }

    /// Patched field width in bits.
    pub const fn size_bits(self) -> u8 {
        self.size_bits
    }

    /// Signed relocation addend.
    pub const fn addend(self) -> i64 {
        self.addend
    }
}

/// Complete deterministic description of one exact per-module native object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactManifest {
    key: PersistentArtifactKey,
    object: ArtifactObjectIdentity,
    abi: ArtifactAbiRequirements,
    definitions: Vec<ArtifactDefinition>,
    rejected_entries: Vec<u32>,
    relocations: Vec<ArtifactRelocation>,
}

impl ArtifactManifest {
    pub(crate) fn embedded_key_bytes(
        bytes: &[u8],
        limits: ArtifactManifestDecodeLimits,
    ) -> Result<&[u8], ArtifactManifestError> {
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
        decoder.take(key_len)
    }

    /// Construct and canonically order a complete closed manifest.
    ///
    /// The initial contract permits no undefined external symbol. Every direct
    /// relocation must target another recorded definition.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactManifestError`] when the key schema, ABI requirements,
    /// definition graph, catalog ordinals, rejected entries, material records,
    /// or relocations are incomplete or inconsistent.
    pub fn try_new(
        key: PersistentArtifactKey,
        object: ArtifactObjectIdentity,
        abi: ArtifactAbiRequirements,
        mut definitions: Vec<ArtifactDefinition>,
        mut rejected_entries: Vec<u32>,
        mut relocations: Vec<ArtifactRelocation>,
    ) -> Result<Self, ArtifactManifestError> {
        definitions.sort_by_key(ArtifactDefinition::identity);
        rejected_entries.sort_unstable();
        relocations.sort_unstable();

        let mut next_entry = 0_u32;
        for definition in &mut definitions {
            definition.entry_ordinal = match definition.linkage {
                ArtifactDefinitionLinkage::CatalogEntry => {
                    let ordinal = ArtifactEntryOrdinal::new(next_entry);
                    next_entry = next_entry
                        .checked_add(1)
                        .ok_or(ArtifactManifestError::TooManyCatalogEntries)?;
                    Some(ordinal)
                }
                ArtifactDefinitionLinkage::InternalBody => None,
            };
        }

        let manifest = Self {
            key,
            object,
            abi,
            definitions,
            rejected_entries,
            relocations,
        };
        manifest.validate()?;
        Ok(manifest)
    }

    /// Decode and completely validate one canonical manifest.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactManifestError`] for malformed, noncanonical,
    /// unsupported, over-limit, or structurally inconsistent input.
    pub fn decode(
        bytes: &[u8],
        limits: ArtifactManifestDecodeLimits,
    ) -> Result<Self, ArtifactManifestError> {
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
        let object =
            ArtifactObjectIdentity::new(decoder.u64()?, Fingerprint::new(decoder.array()?));
        let abi = ArtifactAbiRequirements::new(
            decoder.abi_requirement()?,
            decoder.abi_requirement()?,
            decoder.abi_requirement()?,
            AbiVersion::new(decoder.u16()?, decoder.u16()?),
            decoder.u32()?,
        );

        let definition_count =
            decoder.bounded_len("artifact definitions", limits.max_definitions)?;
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

        let rejected_count =
            decoder.bounded_len("rejected entries", limits.max_rejected_entries)?;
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

        let relocation_count =
            decoder.bounded_len("artifact relocations", limits.max_relocations)?;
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

        let manifest = Self {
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

    /// Encode the manifest in its only accepted canonical binary form.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let key = self.key.canonical_bytes();
        self.canonical_bytes_with_key(&key)
    }

    /// Encode the manifest while reusing the already canonical key payload.
    ///
    /// The text-artifact descriptor retains the key as a distinct allocation,
    /// so its sealing path uses this helper to avoid encoding that key twice.
    pub(crate) fn canonical_bytes_with_key(&self, key: &[u8]) -> Vec<u8> {
        let mut encoder = ManifestEncoder::default();
        encoder.fixed(ARTIFACT_MANIFEST_MAGIC);
        encoder.u32(ARTIFACT_MANIFEST_ENCODING_VERSION);
        encoder.u32(0);
        encoder.bytes(key);
        encoder.u64(self.object.byte_len);
        encoder.fixed(self.object.sha256.as_bytes());
        encoder.abi_requirement(self.abi.runtime_ctx);
        encoder.abi_requirement(self.abi.code_ctx);
        encoder.abi_requirement(self.abi.native_frame);
        encoder.u16(self.abi.helper_catalog.major());
        encoder.u16(self.abi.helper_catalog.minor());
        encoder.u32(self.abi.helper_count);

        encoder.u64(self.definitions.len() as u64);
        for definition in &self.definitions {
            encoder.definition(definition);
        }
        encoder.u64(self.rejected_entries.len() as u64);
        for &entry in &self.rejected_entries {
            encoder.u32(entry);
        }
        encoder.u64(0);
        encoder.u64(self.relocations.len() as u64);
        for relocation in &self.relocations {
            encoder.relocation(*relocation);
        }
        encoder.0
    }

    /// Verify that bytes are the exact object bound by this manifest.
    ///
    /// # Errors
    ///
    /// Returns a typed size or digest mismatch.
    pub fn validate_object(&self, bytes: &[u8]) -> Result<(), ArtifactManifestError> {
        let actual_len = bytes.len() as u64;
        if actual_len != self.object.byte_len {
            return Err(ArtifactManifestError::ObjectSizeMismatch {
                expected: self.object.byte_len,
                actual: actual_len,
            });
        }
        let actual = Fingerprint::new(Sha256::digest(bytes).into());
        if actual != self.object.sha256 {
            return Err(ArtifactManifestError::ObjectDigestMismatch {
                expected: self.object.sha256,
                actual,
            });
        }
        Ok(())
    }

    /// Complete persistent artifact key.
    pub const fn key(&self) -> &PersistentArtifactKey {
        &self.key
    }

    /// Digest of the complete persistent artifact key.
    pub fn artifact(&self) -> ArtifactKeyDigest {
        self.key.digest()
    }

    /// Exact finished-object identity.
    pub const fn object(&self) -> ArtifactObjectIdentity {
        self.object
    }

    /// Runtime binding requirements.
    pub const fn abi(&self) -> ArtifactAbiRequirements {
        self.abi
    }

    /// All definitions in stable identity order.
    pub fn definitions(&self) -> &[ArtifactDefinition] {
        &self.definitions
    }

    /// BEAM entries that retain bytecode-only fallback.
    pub fn rejected_entries(&self) -> &[u32] {
        &self.rejected_entries
    }

    /// All validated artifact-local relocations in canonical order.
    pub fn relocations(&self) -> &[ArtifactRelocation] {
        &self.relocations
    }

    fn validate(&self) -> Result<(), ArtifactManifestError> {
        let key_manifest = self.key.dimensions().schemas.manifest();
        if key_manifest != ARTIFACT_MANIFEST_ENCODING_VERSION {
            return Err(ArtifactManifestError::KeyManifestVersion {
                key: key_manifest,
                manifest: ARTIFACT_MANIFEST_ENCODING_VERSION,
            });
        }
        if self.object.byte_len == 0 {
            return Err(ArtifactManifestError::EmptyObject);
        }
        self.validate_abi()?;
        self.validate_integer_product()?;
        self.validate_scoped_product_graph()?;
        self.validate_borrowed_loop_product_graph()?;
        if self.definitions.is_empty() {
            return Err(ArtifactManifestError::EmptyDefinitions);
        }

        let mut by_identity = BTreeMap::new();
        let mut expected_entry = 0_u32;
        for definition in &self.definitions {
            if by_identity
                .insert(definition.identity, definition)
                .is_some()
            {
                return Err(ArtifactManifestError::DuplicateDefinition {
                    definition: definition.identity,
                });
            }
            if definition.code_size == 0 {
                return Err(ArtifactManifestError::EmptyDefinition {
                    definition: definition.identity,
                });
            }
            match (definition.linkage, definition.entry_ordinal) {
                (ArtifactDefinitionLinkage::CatalogEntry, Some(actual))
                    if actual.get() == expected_entry =>
                {
                    expected_entry = expected_entry
                        .checked_add(1)
                        .ok_or(ArtifactManifestError::TooManyCatalogEntries)?;
                }
                (ArtifactDefinitionLinkage::CatalogEntry, actual) => {
                    return Err(ArtifactManifestError::CatalogOrdinal {
                        definition: definition.identity,
                        expected: ArtifactEntryOrdinal::new(expected_entry),
                        actual,
                    });
                }
                (ArtifactDefinitionLinkage::InternalBody, None) => {}
                (ArtifactDefinitionLinkage::InternalBody, Some(actual)) => {
                    return Err(ArtifactManifestError::InternalBodyOrdinal {
                        definition: definition.identity,
                        actual,
                    });
                }
            }
            let mut targets = BTreeSet::new();
            for &target in &definition.local_contexts {
                if !targets.insert(target) {
                    return Err(ArtifactManifestError::DuplicateLocalBinding {
                        definition: definition.identity,
                        target,
                    });
                }
            }
            for (ordinal, material) in definition.materials.iter().enumerate() {
                if material.byte_len == 0 {
                    return Err(ArtifactManifestError::EmptyMaterial {
                        definition: definition.identity,
                        ordinal: ordinal as u64,
                    });
                }
            }
        }

        for definition in &self.definitions {
            for &target in &definition.local_contexts {
                if !by_identity.contains_key(&target) {
                    return Err(ArtifactManifestError::UnresolvedLocalBinding {
                        definition: definition.identity,
                        target,
                    });
                }
            }
        }

        let mut rejected = BTreeSet::new();
        for &entry in &self.rejected_entries {
            if !rejected.insert(entry) {
                return Err(ArtifactManifestError::DuplicateRejectedEntry { entry });
            }
            if self
                .definitions
                .iter()
                .any(|definition| definition.identity.entry_label() == entry)
            {
                return Err(ArtifactManifestError::RejectedEntryDefined { entry });
            }
        }

        let mut relocation_sites = BTreeSet::new();
        for relocation in &self.relocations {
            let Some(source) = by_identity.get(&relocation.source) else {
                return Err(ArtifactManifestError::UnknownRelocationSource {
                    definition: relocation.source,
                });
            };
            if !by_identity.contains_key(&relocation.target) {
                return Err(ArtifactManifestError::UnknownRelocationTarget {
                    definition: relocation.source,
                    target: relocation.target,
                });
            }
            if !source.local_contexts.contains(&relocation.target) {
                return Err(ArtifactManifestError::UnboundRelocationTarget {
                    definition: relocation.source,
                    target: relocation.target,
                });
            }
            if relocation.offset >= source.code_size {
                return Err(ArtifactManifestError::RelocationOffset {
                    definition: relocation.source,
                    offset: relocation.offset,
                    code_size: source.code_size,
                });
            }
            if !matches!(relocation.size_bits, 8 | 16 | 32 | 64) {
                return Err(ArtifactManifestError::RelocationSize {
                    definition: relocation.source,
                    offset: relocation.offset,
                    size_bits: relocation.size_bits,
                });
            }
            if relocation.kind != ArtifactRelocationKind::PltRelative
                || relocation.encoding != ArtifactRelocationEncoding::X86Branch
                || relocation.size_bits != 32
                || relocation.addend != -4
            {
                return Err(ArtifactManifestError::UnsupportedRelocation {
                    relocation: *relocation,
                });
            }
            if !relocation_sites.insert((relocation.source, relocation.offset)) {
                return Err(ArtifactManifestError::DuplicateRelocationSite {
                    definition: relocation.source,
                    offset: relocation.offset,
                });
            }
        }
        Ok(())
    }

    fn validate_integer_product(&self) -> Result<(), ArtifactManifestError> {
        use crate::NativeExecutionProduct;
        let selected_product_role = |role| {
            matches!(
                role,
                NativeFunctionRole::ExecutionWordIntegerEntry
                    | NativeFunctionRole::ExecutionWordIntegerBody
            )
        };
        match self.key.dimensions().product {
            NativeExecutionProduct::ScopedTermControlAbi30 => {}
            NativeExecutionProduct::BorrowedNativeLoopAbi34 => {
                if self.definitions.iter().any(|definition| {
                    matches!(
                        definition.identity.role(),
                        NativeFunctionRole::ExecutionWordIntegerEntry
                            | NativeFunctionRole::ExecutionWordIntegerBody
                    )
                }) {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
            }
            NativeExecutionProduct::LegacyOwningAbi12 => {
                if self
                    .definitions
                    .iter()
                    .any(|definition| selected_product_role(definition.identity.role()))
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
            }
            NativeExecutionProduct::ExecutionWordIntegerAbi20 => {
                if self.definitions.len() != 2 || self.relocations.len() != 1 {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                let entry = self
                    .definitions
                    .iter()
                    .find(|definition| {
                        definition.identity.role() == NativeFunctionRole::ExecutionWordIntegerEntry
                    })
                    .ok_or(ArtifactManifestError::IntegerProductGraph)?;
                let body = self
                    .definitions
                    .iter()
                    .find(|definition| {
                        definition.identity.role() == NativeFunctionRole::ExecutionWordIntegerBody
                    })
                    .ok_or(ArtifactManifestError::IntegerProductGraph)?;
                if entry.identity.entry_label() != body.identity.entry_label()
                    || entry.linkage != ArtifactDefinitionLinkage::CatalogEntry
                    || body.linkage != ArtifactDefinitionLinkage::InternalBody
                    || entry.calling_convention != ArtifactCallConvention::SystemV
                    || body.calling_convention != ArtifactCallConvention::SystemV
                    || entry.local_contexts != [body.identity]
                    || !body.local_contexts.is_empty()
                    || !entry.materials.is_empty()
                    || !body.materials.is_empty()
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                let relocation = self.relocations[0];
                if relocation.source != entry.identity
                    || relocation.target != body.identity
                    || relocation.size_bits != 32
                    || !matches!(
                        relocation.kind,
                        ArtifactRelocationKind::Relative | ArtifactRelocationKind::PltRelative
                    )
                    || !matches!(
                        relocation.encoding,
                        ArtifactRelocationEncoding::Generic | ArtifactRelocationEncoding::X86Branch
                    )
                {
                    return Err(ArtifactManifestError::IntegerProductGraph);
                }
                for (actual, expected) in [
                    (self.abi.runtime_ctx.minimum_layout, AbiLayout::new(32, 8)),
                    (self.abi.code_ctx.minimum_layout, AbiLayout::new(24, 4)),
                    (self.abi.native_frame.minimum_layout, AbiLayout::new(96, 8)),
                ] {
                    if actual != expected {
                        return Err(ArtifactManifestError::IntegerProductGraph);
                    }
                }
            }
        }
        Ok(())
    }

    fn validate_scoped_product_graph(&self) -> Result<(), ArtifactManifestError> {
        let scoped_role = |role| {
            matches!(
                role,
                NativeFunctionRole::ScopedTermControlEntry
                    | NativeFunctionRole::ScopedTermControlBody
                    | NativeFunctionRole::ScopedTermControlOperationThunk
            )
        };
        let (entry_role, body_role, thunk_role, graph_error, fixed_layouts) =
            match self.key.dimensions().product {
                crate::NativeExecutionProduct::ScopedTermControlAbi30 => {
                    self.key
                        .scoped_term_control_fingerprints()
                        .map_err(|_| ArtifactManifestError::ScopedTermProductGraph)?;
                    (
                        NativeFunctionRole::ScopedTermControlEntry,
                        NativeFunctionRole::ScopedTermControlBody,
                        NativeFunctionRole::ScopedTermControlOperationThunk,
                        ArtifactManifestError::ScopedTermProductGraph,
                        Some([
                            AbiLayout::new(40, 8),
                            AbiLayout::new(32, 8),
                            AbiLayout::new(40, 8),
                        ]),
                    )
                }
                crate::NativeExecutionProduct::LegacyOwningAbi12
                | crate::NativeExecutionProduct::ExecutionWordIntegerAbi20
                | crate::NativeExecutionProduct::BorrowedNativeLoopAbi34 => {
                    for definition in &self.definitions {
                        let role = definition.identity.role();
                        if scoped_role(role) {
                            return Err(ArtifactManifestError::ScopedTermProductGraph);
                        }
                    }
                    return Ok(());
                }
            };
        if self.definitions.len() != 3 || self.relocations.len() < 2 {
            return Err(graph_error);
        }
        let find = |role| {
            self.definitions
                .iter()
                .find(|definition| definition.identity.role() == role)
                .ok_or_else(|| graph_error.clone())
        };
        let entry = find(entry_role)?;
        let body = find(body_role)?;
        let thunk = find(thunk_role)?;
        if entry.linkage != ArtifactDefinitionLinkage::CatalogEntry
            || body.linkage != ArtifactDefinitionLinkage::InternalBody
            || thunk.linkage != ArtifactDefinitionLinkage::InternalBody
            || entry.identity.entry_label() != body.identity.entry_label()
            || entry.identity.entry_label() != thunk.identity.entry_label()
            || entry.local_contexts != [body.identity]
            || body.local_contexts != [thunk.identity]
            || !thunk.local_contexts.is_empty()
            || self.definitions.iter().any(|definition| {
                definition.calling_convention != ArtifactCallConvention::SystemV
                    || !definition.materials.is_empty()
            })
        {
            return Err(graph_error.clone());
        }
        let mut entry_calls = 0;
        let mut body_calls = 0;
        for relocation in &self.relocations {
            if relocation.size_bits != 32
                || !matches!(
                    relocation.kind,
                    ArtifactRelocationKind::Relative | ArtifactRelocationKind::PltRelative
                )
                || !matches!(
                    relocation.encoding,
                    ArtifactRelocationEncoding::Generic | ArtifactRelocationEncoding::X86Branch
                )
            {
                return Err(graph_error.clone());
            }
            if relocation.source == entry.identity && relocation.target == body.identity {
                entry_calls += 1;
            } else if relocation.source == body.identity && relocation.target == thunk.identity {
                body_calls += 1;
            } else {
                return Err(graph_error.clone());
            }
        }
        if entry_calls != 1 || body_calls == 0 {
            return Err(graph_error);
        }
        if let Some(expected_layouts) = fixed_layouts {
            for (actual, expected) in [
                self.abi.runtime_ctx.minimum_layout,
                self.abi.code_ctx.minimum_layout,
                self.abi.native_frame.minimum_layout,
            ]
            .into_iter()
            .zip(expected_layouts)
            {
                if actual != expected {
                    return Err(graph_error.clone());
                }
            }
        }
        Ok(())
    }

    fn validate_borrowed_loop_product_graph(&self) -> Result<(), ArtifactManifestError> {
        let borrowed_role = |role| {
            matches!(
                role,
                NativeFunctionRole::BorrowedNativeLoopEntry
                    | NativeFunctionRole::BorrowedNativeLoopBody
                    | NativeFunctionRole::BorrowedNativeLoopCallExtBoundary
            )
        };
        let graph_error = ArtifactManifestError::BorrowedNativeLoopProductGraph;
        match self.key.dimensions().product {
            crate::NativeExecutionProduct::BorrowedNativeLoopAbi34 => {
                self.key
                    .borrowed_native_loop_fingerprints()
                    .map_err(|_| graph_error.clone())?;
            }
            crate::NativeExecutionProduct::LegacyOwningAbi12
            | crate::NativeExecutionProduct::ExecutionWordIntegerAbi20
            | crate::NativeExecutionProduct::ScopedTermControlAbi30 => {
                if self
                    .definitions
                    .iter()
                    .any(|definition| borrowed_role(definition.identity.role()))
                {
                    return Err(graph_error);
                }
                return Ok(());
            }
        }
        if self.definitions.len() != 3 || self.relocations.len() < 2 {
            return Err(graph_error);
        }
        let find = |role| {
            self.definitions
                .iter()
                .find(|definition| definition.identity.role() == role)
                .ok_or_else(|| graph_error.clone())
        };
        let entry = find(NativeFunctionRole::BorrowedNativeLoopEntry)?;
        let body = find(NativeFunctionRole::BorrowedNativeLoopBody)?;
        let boundary = find(NativeFunctionRole::BorrowedNativeLoopCallExtBoundary)?;
        if entry.linkage != ArtifactDefinitionLinkage::CatalogEntry
            || body.linkage != ArtifactDefinitionLinkage::InternalBody
            || boundary.linkage != ArtifactDefinitionLinkage::InternalBody
            || entry.identity.entry_label() != body.identity.entry_label()
            || entry.identity.entry_label() != boundary.identity.entry_label()
            || entry.local_contexts != [body.identity]
            || body.local_contexts != [boundary.identity]
            || !boundary.local_contexts.is_empty()
            || self.definitions.iter().any(|definition| {
                definition.calling_convention != ArtifactCallConvention::SystemV
                    || !definition.materials.is_empty()
            })
        {
            return Err(graph_error);
        }
        let mut entry_calls = 0;
        let mut boundary_calls = 0;
        for relocation in &self.relocations {
            if relocation.size_bits != 32
                || !matches!(
                    relocation.kind,
                    ArtifactRelocationKind::Relative | ArtifactRelocationKind::PltRelative
                )
                || !matches!(
                    relocation.encoding,
                    ArtifactRelocationEncoding::Generic | ArtifactRelocationEncoding::X86Branch
                )
            {
                return Err(graph_error);
            }
            if relocation.source == entry.identity && relocation.target == body.identity {
                entry_calls += 1;
            } else if relocation.source == body.identity && relocation.target == boundary.identity {
                boundary_calls += 1;
            } else {
                return Err(graph_error);
            }
        }
        if entry_calls != 1 || boundary_calls == 0 {
            return Err(graph_error);
        }
        for (actual, expected) in [
            self.abi.runtime_ctx.minimum_layout,
            self.abi.code_ctx.minimum_layout,
            self.abi.native_frame.minimum_layout,
        ]
        .into_iter()
        .zip([
            AbiLayout::new(56, 8),
            AbiLayout::new(48, 8),
            AbiLayout::new(264, 8),
        ]) {
            if actual != expected {
                return Err(graph_error);
            }
        }
        Ok(())
    }

    fn validate_abi(&self) -> Result<(), ArtifactManifestError> {
        let version = self.key.dimensions().product.abi_version();
        for (what, requirement, expected_kind) in [
            (
                "runtime context",
                self.abi.runtime_ctx,
                AbiKind::RUNTIME_CTX,
            ),
            ("code context", self.abi.code_ctx, AbiKind::CODE_CTX),
            ("native frame", self.abi.native_frame, AbiKind::NATIVE_FRAME),
        ] {
            if requirement.kind != expected_kind {
                return Err(ArtifactManifestError::AbiKind {
                    what,
                    expected: expected_kind,
                    actual: requirement.kind,
                });
            }
            if requirement.minimum_version != version {
                return Err(ArtifactManifestError::AbiVersion {
                    what,
                    expected: version,
                    actual: requirement.minimum_version,
                });
            }
            let layout = requirement.minimum_layout;
            if layout.size() < AbiLayout::of::<AbiHeader>().size()
                || layout.align() < AbiLayout::of::<AbiHeader>().align()
                || !layout.align().is_power_of_two()
            {
                return Err(ArtifactManifestError::AbiLayout { what, layout });
            }
        }
        let expected_count =
            u32::try_from(NativeHelper::COUNT).expect("native helper catalog count fits u32");
        if self.abi.helper_catalog != HELPER_CATALOG_VERSION
            || self.abi.helper_count != expected_count
        {
            return Err(ArtifactManifestError::HelperRequirement {
                expected_version: HELPER_CATALOG_VERSION,
                actual_version: self.abi.helper_catalog,
                expected_count,
                actual_count: self.abi.helper_count,
            });
        }
        Ok(())
    }
}

/// Why a per-module artifact manifest is invalid or incompatible.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtifactManifestError {
    /// The product identity is known but has no independently qualified graph.
    UnsupportedProduct(crate::NativeExecutionProduct),
    /// The selected integer product lacks its exact entry/body/relocation graph.
    IntegerProductGraph,
    /// The scoped term product lacks its exact entry/body/thunk graph.
    ScopedTermProductGraph,
    /// The borrowed-loop product lacks its exact entry/body/boundary graph.
    BorrowedNativeLoopProductGraph,
    /// The fixed manifest prefix did not match.
    InvalidMagic,
    /// Only the exact current pre-1.0 schema is accepted.
    UnsupportedVersion(u32),
    /// Reserved header bits must remain zero.
    HeaderFlags(u32),
    /// Input ended before a field was complete.
    Truncated,
    /// Bytes remained after the one encoded manifest.
    TrailingBytes(usize),
    /// A count or length exceeded its hard correctness bound.
    Limit {
        /// The bounded field.
        what: &'static str,
        /// Decoded value.
        actual: u64,
        /// Configured maximum.
        limit: usize,
    },
    /// A wire length did not fit the host address space.
    HostSize(&'static str),
    /// A tag is not defined by this schema.
    UnknownTag {
        /// Tagged value family.
        kind: &'static str,
        /// Unrecognized tag.
        tag: u8,
    },
    /// A reserved field was nonzero.
    Reserved {
        /// Owning record.
        what: &'static str,
        /// Unexpected value.
        actual: u8,
    },
    /// An inventory was not in strictly increasing canonical order.
    NonCanonicalOrder(&'static str),
    /// The embedded key could not be decoded.
    ArtifactKey(ArtifactKeyDecodeError),
    /// The key names a different manifest schema.
    KeyManifestVersion {
        /// Schema named by the key.
        key: u32,
        /// Schema used by the manifest bytes.
        manifest: u32,
    },
    /// A finished object cannot be empty.
    EmptyObject,
    /// The supplied object length differs from the manifest.
    ObjectSizeMismatch {
        /// Manifest length.
        expected: u64,
        /// Supplied length.
        actual: u64,
    },
    /// The supplied object digest differs from the manifest.
    ObjectDigestMismatch {
        /// Manifest digest.
        expected: Fingerprint,
        /// Supplied digest.
        actual: Fingerprint,
    },
    /// A serialized material length differs from its manifest record.
    MaterialSizeMismatch {
        /// Manifest length.
        expected: u64,
        /// Supplied length.
        actual: u64,
    },
    /// A serialized material digest differs from its manifest record.
    MaterialDigestMismatch {
        /// Manifest digest.
        expected: Fingerprint,
        /// Supplied digest.
        actual: Fingerprint,
    },
    /// One ABI requirement names the wrong opaque layout.
    AbiKind {
        /// Requirement name.
        what: &'static str,
        /// Required kind.
        expected: AbiKind,
        /// Encoded kind.
        actual: AbiKind,
    },
    /// One ABI requirement does not match the key's native ABI version.
    AbiVersion {
        /// Requirement name.
        what: &'static str,
        /// Key version.
        expected: AbiVersion,
        /// Encoded version.
        actual: AbiVersion,
    },
    /// One ABI prefix cannot contain a valid common header.
    AbiLayout {
        /// Requirement name.
        what: &'static str,
        /// Invalid layout.
        layout: AbiLayout,
    },
    /// Helper version or dense entry count differs from this manifest schema.
    HelperRequirement {
        /// Catalog version owned by this crate.
        expected_version: AbiVersion,
        /// Encoded catalog version.
        actual_version: AbiVersion,
        /// Catalog entry count owned by this crate.
        expected_count: u32,
        /// Encoded required count.
        actual_count: u32,
    },
    /// A module object must define at least one native function.
    EmptyDefinitions,
    /// A definition identity appeared more than once.
    DuplicateDefinition {
        /// Repeated definition.
        definition: NativeFunctionIdentity,
    },
    /// A definition's object symbol has zero size.
    EmptyDefinition {
        /// Empty definition.
        definition: NativeFunctionIdentity,
    },
    /// A typed material cannot name an empty serialized blob.
    EmptyMaterial {
        /// Owning definition.
        definition: NativeFunctionIdentity,
        /// Dense material ordinal.
        ordinal: u64,
    },
    /// The catalog count cannot fit its stable ordinal representation.
    TooManyCatalogEntries,
    /// A catalog definition did not use the canonical dense ordinal.
    CatalogOrdinal {
        /// Catalog definition.
        definition: NativeFunctionIdentity,
        /// Ordinal implied by canonical definition order.
        expected: ArtifactEntryOrdinal,
        /// Encoded ordinal.
        actual: Option<ArtifactEntryOrdinal>,
    },
    /// An internal implementation body incorrectly received a catalog ordinal.
    InternalBodyOrdinal {
        /// Internal definition.
        definition: NativeFunctionIdentity,
        /// Unexpected ordinal.
        actual: ArtifactEntryOrdinal,
    },
    /// One dense local-context target appeared more than once.
    DuplicateLocalBinding {
        /// Calling definition.
        definition: NativeFunctionIdentity,
        /// Repeated target.
        target: NativeFunctionIdentity,
    },
    /// A dense local-context target is absent from the object.
    UnresolvedLocalBinding {
        /// Calling definition.
        definition: NativeFunctionIdentity,
        /// Missing target.
        target: NativeFunctionIdentity,
    },
    /// A rejected entry label appeared more than once.
    DuplicateRejectedEntry {
        /// Repeated BEAM entry label.
        entry: u32,
    },
    /// A rejected BEAM entry also has a native definition.
    RejectedEntryDefined {
        /// Conflicting BEAM entry label.
        entry: u32,
    },
    /// The initial schema rejects every undefined external symbol.
    ExternalImportsUnsupported {
        /// Encoded import count.
        actual: u64,
    },
    /// A relocation source is absent from the object.
    UnknownRelocationSource {
        /// Missing source definition.
        definition: NativeFunctionIdentity,
    },
    /// A relocation target is absent from the closed local graph.
    UnknownRelocationTarget {
        /// Calling definition.
        definition: NativeFunctionIdentity,
        /// Missing target definition.
        target: NativeFunctionIdentity,
    },
    /// A relocation target has no matching dense local-context binding.
    UnboundRelocationTarget {
        /// Calling definition.
        definition: NativeFunctionIdentity,
        /// Target missing from the source context table.
        target: NativeFunctionIdentity,
    },
    /// A relocation site is outside its source symbol.
    RelocationOffset {
        /// Source definition.
        definition: NativeFunctionIdentity,
        /// Invalid byte offset.
        offset: u64,
        /// Recorded source symbol size.
        code_size: u64,
    },
    /// A relocation field width is unsupported.
    RelocationSize {
        /// Source definition.
        definition: NativeFunctionIdentity,
        /// Relocation byte offset.
        offset: u64,
        /// Invalid field width.
        size_bits: u8,
    },
    /// A relocation is outside the one reviewed baseline ELF form.
    UnsupportedRelocation {
        /// Rejected relocation.
        relocation: ArtifactRelocation,
    },
    /// More than one relocation claims the same source byte offset.
    DuplicateRelocationSite {
        /// Source definition.
        definition: NativeFunctionIdentity,
        /// Repeated byte offset.
        offset: u64,
    },
}

impl fmt::Display for ArtifactManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid artifact manifest: {self:?}")
    }
}

impl std::error::Error for ArtifactManifestError {}

impl From<ArtifactKeyDecodeError> for ArtifactManifestError {
    fn from(error: ArtifactKeyDecodeError) -> Self {
        Self::ArtifactKey(error)
    }
}

#[derive(Default)]
struct ManifestEncoder(Vec<u8>);

impl ManifestEncoder {
    fn fixed(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn u16(&mut self, value: u16) {
        self.fixed(&value.to_le_bytes());
    }

    fn u32(&mut self, value: u32) {
        self.fixed(&value.to_le_bytes());
    }

    fn u64(&mut self, value: u64) {
        self.fixed(&value.to_le_bytes());
    }

    fn i64(&mut self, value: i64) {
        self.fixed(&value.to_le_bytes());
    }

    fn bytes(&mut self, value: &[u8]) {
        self.u64(value.len() as u64);
        self.fixed(value);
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
    bytes: &'a [u8],
    position: usize,
    limits: ArtifactManifestDecodeLimits,
}

impl<'a> ManifestDecoder<'a> {
    const fn new(bytes: &'a [u8], limits: ArtifactManifestDecodeLimits) -> Self {
        Self {
            bytes,
            position: 0,
            limits,
        }
    }

    fn remaining(&self) -> usize {
        self.bytes.len() - self.position
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ArtifactManifestError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(ArtifactManifestError::Truncated)?;
        if end > self.bytes.len() {
            return Err(ArtifactManifestError::Truncated);
        }
        let value = &self.bytes[self.position..end];
        self.position = end;
        Ok(value)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], ArtifactManifestError> {
        Ok(self.take(N)?.try_into().expect("length checked above"))
    }

    fn u8(&mut self) -> Result<u8, ArtifactManifestError> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, ArtifactManifestError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    fn u32(&mut self) -> Result<u32, ArtifactManifestError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> Result<u64, ArtifactManifestError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn i64(&mut self) -> Result<i64, ArtifactManifestError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    fn bounded_len(
        &mut self,
        what: &'static str,
        limit: usize,
    ) -> Result<usize, ArtifactManifestError> {
        let value = self.u64()?;
        if value > limit as u64 {
            return Err(ArtifactManifestError::Limit {
                what,
                actual: value,
                limit,
            });
        }
        usize::try_from(value).map_err(|_| ArtifactManifestError::HostSize(what))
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
        let role = match self.u8()? {
            0 => NativeFunctionRole::Entry,
            1 => NativeFunctionRole::TailBody,
            2 => NativeFunctionRole::TailEntry,
            3 => NativeFunctionRole::FusedCall,
            4 => NativeFunctionRole::FusedBody,
            5 => NativeFunctionRole::FusedEntry,
            6 => NativeFunctionRole::FusedTail,
            7 => NativeFunctionRole::ExecutionWordIntegerEntry,
            8 => NativeFunctionRole::ExecutionWordIntegerBody,
            9 => NativeFunctionRole::ScopedTermControlEntry,
            10 => NativeFunctionRole::ScopedTermControlBody,
            11 => NativeFunctionRole::ScopedTermControlOperationThunk,
            18 => NativeFunctionRole::BorrowedNativeLoopEntry,
            19 => NativeFunctionRole::BorrowedNativeLoopBody,
            20 => NativeFunctionRole::BorrowedNativeLoopCallExtBoundary,
            tag => {
                return Err(ArtifactManifestError::UnknownTag {
                    kind: "native function role",
                    tag,
                });
            }
        };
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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::BeamSourceIdentity;
    use dreamvm_loader::parse_beam;

    use super::*;
    use crate::{
        ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, CpuProfile,
        RuntimeIdentity, TargetSpec,
    };

    fn fixture_source() -> BeamSourceIdentity {
        parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("committed factorial fixture parses")
            .source_identity
    }

    fn key() -> PersistentArtifactKey {
        PersistentArtifactKey::try_new(
            fixture_source(),
            ArtifactDimensions {
                product: crate::NativeExecutionProduct::LegacyOwningAbi12,
                schemas: ArtifactSchemaVersions::new(
                    ARTIFACT_MANIFEST_ENCODING_VERSION,
                    2,
                    3,
                    4,
                    5,
                    6,
                    7,
                    8,
                ),
                compiler: CompilerIdentity {
                    backend: "cranelift".to_owned(),
                    version: "0.127.0".to_owned(),
                    shared_flags: BTreeMap::new(),
                },
                target: TargetSpec {
                    cpu_profile: CpuProfile::Baseline,
                    ..TargetSpec::baseline_x86_64_linux()
                },
                codegen: CodegenPolicy::initial_static_object(),
                runtime: RuntimeIdentity {
                    otp_release: "29.0.5".to_owned(),
                    runtime_profile: "full".to_owned(),
                    runtime_archives: BTreeMap::from([(
                        "otp".to_owned(),
                        Fingerprint::new([0x33; 32]),
                    )]),
                    features: BTreeSet::from(["native-code".to_owned()]),
                    capabilities: BTreeSet::from(["timers".to_owned()]),
                    helper_abi: Fingerprint::new([0x11; 32]),
                    bif_abi: Fingerprint::new([0x22; 32]),
                },
            },
        )
        .expect("raw fixture has a persistent key")
    }

    fn abi() -> ArtifactAbiRequirements {
        let version = crate::NativeExecutionProduct::LegacyOwningAbi12.abi_version();
        ArtifactAbiRequirements::new(
            AbiRequirement {
                kind: AbiKind::RUNTIME_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(48, 8),
            },
            AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(72, 8),
            },
            AbiRequirement {
                kind: AbiKind::NATIVE_FRAME,
                minimum_version: version,
                minimum_layout: AbiLayout::new(96, 8),
            },
            HELPER_CATALOG_VERSION,
            NativeHelper::COUNT as u32,
        )
    }

    fn borrowed_key() -> PersistentArtifactKey {
        let mut dimensions = key().dimensions().clone();
        dimensions.product = crate::NativeExecutionProduct::BorrowedNativeLoopAbi34;
        PersistentArtifactKey::try_new_borrowed_native_loop(
            fixture_source(),
            dimensions,
            Fingerprint::new([0x91; 32]),
            Fingerprint::new([0x92; 32]),
        )
        .expect("borrowed product key includes plan and layout commitments")
    }

    fn borrowed_abi() -> ArtifactAbiRequirements {
        let version = crate::NativeExecutionProduct::BorrowedNativeLoopAbi34.abi_version();
        ArtifactAbiRequirements::new(
            AbiRequirement {
                kind: AbiKind::RUNTIME_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(56, 8),
            },
            AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(48, 8),
            },
            AbiRequirement {
                kind: AbiKind::NATIVE_FRAME,
                minimum_version: version,
                minimum_layout: AbiLayout::new(264, 8),
            },
            HELPER_CATALOG_VERSION,
            NativeHelper::COUNT as u32,
        )
    }

    fn identities() -> (NativeFunctionIdentity, NativeFunctionIdentity) {
        (
            NativeFunctionIdentity::new(2, NativeFunctionRole::Entry),
            NativeFunctionIdentity::new(2, NativeFunctionRole::TailBody),
        )
    }

    fn definitions(reverse: bool) -> Vec<ArtifactDefinition> {
        let (entry, body) = identities();
        let values = [
            ArtifactDefinition::new(
                entry,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                32,
                vec![body],
                vec![ArtifactMaterial::from_bytes(
                    ArtifactMaterialKind::LiteralEtf,
                    &[131, 97, 7],
                )],
            ),
            ArtifactDefinition::new(
                body,
                ArtifactDefinitionLinkage::InternalBody,
                ArtifactCallConvention::Tail,
                24,
                Vec::new(),
                Vec::new(),
            ),
        ];
        if reverse {
            values.into_iter().rev().collect()
        } else {
            values.into()
        }
    }

    fn manifest(reverse: bool) -> ArtifactManifest {
        let (entry, body) = identities();
        let mut relocations = vec![ArtifactRelocation::new(
            entry,
            4,
            body,
            ArtifactRelocationKind::PltRelative,
            ArtifactRelocationEncoding::X86Branch,
            32,
            -4,
        )];
        if reverse {
            relocations.reverse();
        }
        ArtifactManifest::try_new(
            key(),
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi(),
            definitions(reverse),
            if reverse { vec![99, 77] } else { vec![77, 99] },
            relocations,
        )
        .expect("test manifest is complete")
    }

    fn leaf_manifest() -> ArtifactManifest {
        ArtifactManifest::try_new(
            key(),
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi(),
            vec![ArtifactDefinition::new(
                identities().0,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                8,
                Vec::new(),
                Vec::new(),
            )],
            Vec::new(),
            Vec::new(),
        )
        .expect("closed leaf manifest")
    }

    fn truncated_with_count(bytes: &[u8], offset: usize, count: usize) -> Vec<u8> {
        let mut truncated = bytes[..offset + 8].to_vec();
        truncated[offset..].copy_from_slice(&(count as u64).to_le_bytes());
        truncated
    }

    #[test]
    fn manifest_encoding_is_canonical_and_round_trips() {
        let forward = manifest(false);
        let reverse = manifest(true);
        let bytes = forward.canonical_bytes();

        assert_eq!(bytes, reverse.canonical_bytes());
        assert_eq!(
            ArtifactManifest::decode(&bytes, ArtifactManifestDecodeLimits::default()),
            Ok(forward.clone())
        );
        assert_eq!(
            &bytes[..16],
            &[
                b'D', b'R', b'E', b'A', b'M', b'A', b'M', b'F', 1, 0, 0, 0, 0, 0, 0, 0
            ]
        );
        assert_eq!(
            Fingerprint::new(Sha256::digest(&bytes).into()).to_string(),
            "0794627460104f4336d8bc3e87301e10342a6a3789be409fa5f016201f7bd37b"
        );
        assert_eq!(
            forward.definitions()[0].entry_ordinal(),
            Some(ArtifactEntryOrdinal::new(0))
        );
        assert_eq!(forward.definitions()[1].entry_ordinal(), None);
        assert_eq!(
            forward.definitions()[0].symbol(forward.artifact()),
            ArtifactFunctionSymbol::new(forward.artifact(), identities().0)
        );
        assert_eq!(
            forward.definitions()[0].materials()[0].linker_name(
                ArtifactKeyDigest::new([0xab; 32]),
                identities().0,
                0
            ),
            concat!(
                "dream_aot_m01_a",
                "abababababababababababababababababababababababababababababababab",
                "_e00000002_r00_o00000000_k01"
            )
        );
    }

    #[test]
    fn borrowed_loop_manifest_requires_the_exact_entry_body_boundary_graph() {
        let entry = NativeFunctionIdentity::new(44, NativeFunctionRole::BorrowedNativeLoopEntry);
        let body = NativeFunctionIdentity::new(44, NativeFunctionRole::BorrowedNativeLoopBody);
        let boundary =
            NativeFunctionIdentity::new(44, NativeFunctionRole::BorrowedNativeLoopCallExtBoundary);
        let definitions = vec![
            ArtifactDefinition::new(
                entry,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                32,
                vec![body],
                Vec::new(),
            ),
            ArtifactDefinition::new(
                body,
                ArtifactDefinitionLinkage::InternalBody,
                ArtifactCallConvention::SystemV,
                64,
                vec![boundary],
                Vec::new(),
            ),
            ArtifactDefinition::new(
                boundary,
                ArtifactDefinitionLinkage::InternalBody,
                ArtifactCallConvention::SystemV,
                32,
                Vec::new(),
                Vec::new(),
            ),
        ];
        let entry_relocation = ArtifactRelocation::new(
            entry,
            8,
            body,
            ArtifactRelocationKind::PltRelative,
            ArtifactRelocationEncoding::X86Branch,
            32,
            -4,
        );
        let boundary_relocation = ArtifactRelocation::new(
            body,
            16,
            boundary,
            ArtifactRelocationKind::PltRelative,
            ArtifactRelocationEncoding::X86Branch,
            32,
            -4,
        );
        let valid = ArtifactManifest::try_new(
            borrowed_key(),
            ArtifactObjectIdentity::from_bytes(b"borrowed loop object"),
            borrowed_abi(),
            definitions.clone(),
            Vec::new(),
            vec![entry_relocation, boundary_relocation],
        )
        .expect("closed borrowed-loop definition graph");
        assert_eq!(
            ArtifactManifest::decode(
                &valid.canonical_bytes(),
                ArtifactManifestDecodeLimits::default()
            ),
            Ok(valid.clone())
        );

        assert_eq!(
            ArtifactManifest::try_new(
                borrowed_key(),
                ArtifactObjectIdentity::from_bytes(b"borrowed loop missing boundary"),
                borrowed_abi(),
                definitions,
                Vec::new(),
                vec![entry_relocation],
            ),
            Err(ArtifactManifestError::BorrowedNativeLoopProductGraph)
        );

        let actual_abi = borrowed_abi();
        let incorrect_runtime = AbiRequirement {
            minimum_layout: AbiLayout::new(64, 8),
            ..actual_abi.runtime_ctx()
        };
        let incorrect_abi = ArtifactAbiRequirements::new(
            incorrect_runtime,
            actual_abi.code_ctx(),
            actual_abi.native_frame(),
            actual_abi.helper_catalog(),
            actual_abi.helper_count(),
        );
        assert_eq!(
            ArtifactManifest::try_new(
                borrowed_key(),
                ArtifactObjectIdentity::from_bytes(b"borrowed loop wrong prefix"),
                incorrect_abi,
                valid.definitions.clone(),
                Vec::new(),
                valid.relocations.clone(),
            ),
            Err(ArtifactManifestError::BorrowedNativeLoopProductGraph)
        );
    }

    #[test]
    fn portable_module_material_kinds_round_trip_without_value_payloads() {
        let entry = identities().0;
        let materials = vec![
            ArtifactMaterial::from_bytes(
                ArtifactMaterialKind::ModuleValueCoordinate,
                b"private-coordinate",
            ),
            ArtifactMaterial::from_bytes(
                ArtifactMaterialKind::ModuleSelectCases,
                b"private-select-coordinates",
            ),
        ];
        let manifest = ArtifactManifest::try_new(
            key(),
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi(),
            vec![ArtifactDefinition::new(
                entry,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                8,
                Vec::new(),
                materials.clone(),
            )],
            Vec::new(),
            Vec::new(),
        )
        .expect("portable coordinate materials form a closed manifest");

        let decoded = ArtifactManifest::decode(
            &manifest.canonical_bytes(),
            ArtifactManifestDecodeLimits::default(),
        )
        .expect("portable coordinate material tags decode");
        assert_eq!(decoded.definitions()[0].materials(), materials);
    }

    #[test]
    fn object_identity_is_checked_before_consumption() {
        let manifest = manifest(false);
        assert_eq!(manifest.validate_object(b"object"), Ok(()));
        assert_eq!(
            manifest.definitions()[0].materials()[0].validate_bytes(&[131, 97, 7]),
            Ok(())
        );
        assert!(matches!(
            manifest.validate_object(b"short"),
            Err(ArtifactManifestError::ObjectSizeMismatch { .. })
        ));
        assert!(matches!(
            manifest.validate_object(b"abcdef"),
            Err(ArtifactManifestError::ObjectDigestMismatch { .. })
        ));
    }

    #[test]
    fn constructor_rejects_incomplete_definition_graphs() {
        let (entry, body) = identities();
        let duplicate = vec![
            ArtifactDefinition::new(
                entry,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                8,
                Vec::new(),
                Vec::new(),
            ),
            ArtifactDefinition::new(
                entry,
                ArtifactDefinitionLinkage::CatalogEntry,
                ArtifactCallConvention::SystemV,
                8,
                Vec::new(),
                Vec::new(),
            ),
        ];
        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                abi(),
                duplicate,
                Vec::new(),
                Vec::new(),
            ),
            Err(ArtifactManifestError::DuplicateDefinition { .. })
        ));

        let dangling = vec![ArtifactDefinition::new(
            entry,
            ArtifactDefinitionLinkage::CatalogEntry,
            ArtifactCallConvention::SystemV,
            8,
            vec![body],
            Vec::new(),
        )];
        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                abi(),
                dangling,
                Vec::new(),
                Vec::new(),
            ),
            Err(ArtifactManifestError::UnresolvedLocalBinding { .. })
        ));

        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                abi(),
                definitions(false),
                vec![entry.entry_label()],
                Vec::new(),
            ),
            Err(ArtifactManifestError::RejectedEntryDefined { .. })
        ));
    }

    #[test]
    fn constructor_rejects_incompatible_abi_and_relocations() {
        let version = crate::NativeExecutionProduct::LegacyOwningAbi12.abi_version();
        let wrong_abi = ArtifactAbiRequirements::new(
            AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(48, 8),
            },
            abi().code_ctx(),
            abi().native_frame(),
            HELPER_CATALOG_VERSION,
            NativeHelper::COUNT as u32,
        );
        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                wrong_abi,
                definitions(false),
                Vec::new(),
                Vec::new(),
            ),
            Err(ArtifactManifestError::AbiKind { .. })
        ));

        let (entry, body) = identities();
        let out_of_range = ArtifactRelocation::new(
            entry,
            32,
            body,
            ArtifactRelocationKind::Relative,
            ArtifactRelocationEncoding::X86Branch,
            32,
            -4,
        );
        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                abi(),
                definitions(false),
                Vec::new(),
                vec![out_of_range],
            ),
            Err(ArtifactManifestError::RelocationOffset { .. })
        ));
    }

    #[test]
    fn relocation_free_dense_context_bindings_round_trip() {
        let (_, body) = identities();
        let mut definitions = definitions(false);
        definitions[1].local_contexts.push(body);
        let manifest = ArtifactManifest::try_new(
            key(),
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi(),
            definitions,
            Vec::new(),
            Vec::new(),
        )
        .expect("unused cross and self bindings need no fabricated relocation");
        let bytes = manifest.canonical_bytes();
        assert_eq!(
            ArtifactManifest::decode(&bytes, ArtifactManifestDecodeLimits::default()),
            Ok(manifest)
        );
    }

    #[test]
    fn actual_relocation_requires_a_declared_context_binding() {
        let (entry, body) = identities();
        let mut definitions = definitions(false);
        definitions[0].local_contexts.clear();
        assert!(matches!(
            ArtifactManifest::try_new(
                key(),
                ArtifactObjectIdentity::from_bytes(b"object"),
                abi(),
                definitions,
                Vec::new(),
                vec![ArtifactRelocation::new(
                    entry,
                    4,
                    body,
                    ArtifactRelocationKind::PltRelative,
                    ArtifactRelocationEncoding::X86Branch,
                    32,
                    -4,
                )],
            ),
            Err(ArtifactManifestError::UnboundRelocationTarget {
                definition,
                target,
            }) if definition == entry && target == body
        ));
    }

    #[test]
    fn decoder_rejects_header_damage_limits_and_trailing_bytes() {
        let bytes = manifest(false).canonical_bytes();

        let mut wrong_magic = bytes.clone();
        wrong_magic[0] ^= 0xff;
        assert_eq!(
            ArtifactManifest::decode(&wrong_magic, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::InvalidMagic)
        );

        let mut flags = bytes.clone();
        flags[12] = 1;
        assert_eq!(
            ArtifactManifest::decode(&flags, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::HeaderFlags(1))
        );

        let mut version = bytes.clone();
        version[8] = 2;
        assert_eq!(
            ArtifactManifest::decode(&version, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::UnsupportedVersion(2))
        );

        let mut external_import = bytes.clone();
        let external_import_offset = external_import.len() - 46;
        external_import[external_import_offset] = 1;
        assert_eq!(
            ArtifactManifest::decode(&external_import, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::ExternalImportsUnsupported { actual: 1 })
        );

        let mut reserved = bytes.clone();
        let relocation_reserved_offset = reserved.len() - 9;
        reserved[relocation_reserved_offset] = 1;
        assert_eq!(
            ArtifactManifest::decode(&reserved, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::Reserved {
                what: "artifact relocation",
                actual: 1,
            })
        );

        let limits = ArtifactManifestDecodeLimits {
            max_definitions: 1,
            ..ArtifactManifestDecodeLimits::default()
        };
        assert!(matches!(
            ArtifactManifest::decode(&bytes, limits),
            Err(ArtifactManifestError::Limit {
                what: "artifact definitions",
                ..
            })
        ));

        assert_eq!(
            ArtifactManifest::decode(
                &bytes[..bytes.len() - 1],
                ArtifactManifestDecodeLimits::default()
            ),
            Err(ArtifactManifestError::Truncated)
        );

        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            ArtifactManifest::decode(&trailing, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::TrailingBytes(1))
        );
    }

    #[test]
    fn decoder_rejects_unknown_tags_and_noncanonical_definition_order() {
        let mut bytes = manifest(false).canonical_bytes();
        let key_len = u64::from_le_bytes(bytes[16..24].try_into().expect("key length")) as usize;
        let definition_start = 24 + key_len + 40 + (3 * 16) + 8 + 8;

        for role_tag in [12, 13, 14, 15, 16, 17] {
            let mut unknown_role = bytes.clone();
            unknown_role[definition_start + 4] = role_tag;
            assert!(matches!(
                ArtifactManifest::decode(&unknown_role, ArtifactManifestDecodeLimits::default()),
                Err(ArtifactManifestError::UnknownTag {
                    kind: "native function role",
                    tag,
                }) if tag == role_tag
            ));
        }

        for role_tag in [18, 19, 20] {
            let mut recognized_role = bytes.clone();
            recognized_role[definition_start + 4] = role_tag;
            assert!(!matches!(
                ArtifactManifest::decode(&recognized_role, ArtifactManifestDecodeLimits::default()),
                Err(ArtifactManifestError::UnknownTag {
                    kind: "native function role",
                    ..
                })
            ));
        }

        // These records are variable length in the main fixture, so create a
        // fixed-width pair without local contexts or materials before swapping.
        let (entry, body) = identities();
        let fixed = ArtifactManifest::try_new(
            key(),
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi(),
            vec![
                ArtifactDefinition::new(
                    entry,
                    ArtifactDefinitionLinkage::CatalogEntry,
                    ArtifactCallConvention::SystemV,
                    8,
                    Vec::new(),
                    Vec::new(),
                ),
                ArtifactDefinition::new(
                    body,
                    ArtifactDefinitionLinkage::CatalogEntry,
                    ArtifactCallConvention::SystemV,
                    8,
                    Vec::new(),
                    Vec::new(),
                ),
            ],
            Vec::new(),
            Vec::new(),
        )
        .expect("fixed-width manifest");
        bytes = fixed.canonical_bytes();
        let key_len = u64::from_le_bytes(bytes[16..24].try_into().expect("key length")) as usize;
        let first = 24 + key_len + 40 + (3 * 16) + 8 + 8;
        const RECORD_LEN: usize = 36;
        let second = first + RECORD_LEN;
        let first_record = bytes[first..second].to_vec();
        let second_record = bytes[second..second + RECORD_LEN].to_vec();
        bytes[first..second].copy_from_slice(&second_record);
        bytes[second..second + RECORD_LEN].copy_from_slice(&first_record);
        assert_eq!(
            ArtifactManifest::decode(&bytes, ArtifactManifestDecodeLimits::default()),
            Err(ArtifactManifestError::NonCanonicalOrder(
                "artifact definitions"
            ))
        );
    }

    #[test]
    fn large_in_limit_truncated_counts_do_not_drive_preallocation() {
        let limits = ArtifactManifestDecodeLimits::default();
        let bytes = leaf_manifest().canonical_bytes();
        let key_len = u64::from_le_bytes(bytes[16..24].try_into().expect("key length")) as usize;
        let definition_count = 24 + key_len + 40 + (3 * 16) + 8;
        let definition_start = definition_count + 8;
        let local_count = definition_start + 20;
        let material_count = local_count + 8;
        let rejected_count = definition_start + 36;
        let relocation_count = rejected_count + 8 + 8;

        for (offset, count) in [
            (definition_count, limits.max_definitions),
            (local_count, limits.max_local_bindings_per_definition),
            (material_count, limits.max_materials_per_definition),
            (rejected_count, limits.max_rejected_entries),
            (relocation_count, limits.max_relocations),
        ] {
            let truncated = truncated_with_count(&bytes, offset, count);
            assert_eq!(
                ArtifactManifest::decode(&truncated, limits),
                Err(ArtifactManifestError::Truncated)
            );
        }
    }
}
