//! Data models for the deterministic per-module native artifact manifest.

use std::fmt::{self, Write};

use sha2::{Digest, Sha256};

use crate::symbol::push_hex_byte;
use crate::{
    AbiRequirement, AbiVersion, ArtifactEntryOrdinal, ArtifactFunctionSymbol,
    ArtifactKeyDecodeError, ArtifactKeyDigest, Fingerprint, NativeFunctionIdentity,
    PersistentArtifactKey,
};

use super::codec;

/// Exact encoding accepted by [`ArtifactManifest::decode`].
pub const ARTIFACT_MANIFEST_ENCODING_VERSION: u32 = 1;

/// Version of deterministic object symbols for serialized material blobs.
pub const ARTIFACT_MATERIAL_SYMBOL_ENCODING_VERSION: u8 = 1;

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
    pub(crate) byte_len: u64,
    pub(crate) sha256: Fingerprint,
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
    pub(crate) runtime_ctx: AbiRequirement,
    pub(crate) code_ctx: AbiRequirement,
    pub(crate) native_frame: AbiRequirement,
    pub(crate) helper_catalog: AbiVersion,
    pub(crate) helper_count: u32,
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
    pub(crate) kind: ArtifactMaterialKind,
    pub(crate) byte_len: u64,
    pub(crate) sha256: Fingerprint,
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
        write!(name, "{:08x}", owner.entry_label()).expect("writing to String cannot fail");
        name.push_str("_r");
        push_hex_byte(&mut name, owner.role().code());
        name.push_str("_o");
        write!(name, "{ordinal:08x}").expect("writing to String cannot fail");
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

/// One function emitted into the per-module object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactDefinition {
    pub(crate) identity: NativeFunctionIdentity,
    pub(crate) linkage: ArtifactDefinitionLinkage,
    pub(crate) calling_convention: ArtifactCallConvention,
    pub(crate) entry_ordinal: Option<ArtifactEntryOrdinal>,
    pub(crate) code_size: u64,
    pub(crate) local_contexts: Vec<NativeFunctionIdentity>,
    pub(crate) materials: Vec<ArtifactMaterial>,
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
    pub(crate) source: NativeFunctionIdentity,
    pub(crate) offset: u64,
    pub(crate) target: NativeFunctionIdentity,
    pub(crate) kind: ArtifactRelocationKind,
    pub(crate) encoding: ArtifactRelocationEncoding,
    pub(crate) size_bits: u8,
    pub(crate) addend: i64,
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
    pub(crate) key: PersistentArtifactKey,
    pub(crate) object: ArtifactObjectIdentity,
    pub(crate) abi: ArtifactAbiRequirements,
    pub(crate) definitions: Vec<ArtifactDefinition>,
    pub(crate) rejected_entries: Vec<u32>,
    pub(crate) relocations: Vec<ArtifactRelocation>,
}

impl ArtifactManifest {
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
        codec::decode_manifest(bytes, limits)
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
        codec::encode_manifest(self, key)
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
    /// The scoped transaction product lacks its exact entry/body/thunk graph.
    ScopedTransactionProductGraph,
    /// The canonical run lacks its exact emitted entry graph.
    CanonicalRunProductGraph,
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
        /// Maximum accepted value.
        limit: usize,
    },
    /// A wire length did not fit the host address space.
    HostSize(&'static str),
    /// A tagged value is not defined by this schema.
    UnknownTag {
        /// Tagged value family.
        kind: &'static str,
        /// Unrecognized tag.
        tag: u8,
    },
    /// Reserved bits were not zero.
    Reserved {
        /// Structure containing the reserved field.
        what: &'static str,
        /// Nonzero decoded value.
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
        expected: crate::AbiKind,
        /// Encoded kind.
        actual: crate::AbiKind,
    },
    /// One ABI requirement does not match the key's native ABI version.
    AbiVersion {
        /// Requirement name.
        what: &'static str,
        /// Key version.
        expected: crate::AbiVersion,
        /// Encoded version.
        actual: crate::AbiVersion,
    },
    /// One ABI prefix cannot contain a valid common header.
    AbiLayout {
        /// Requirement name.
        what: &'static str,
        /// Invalid layout.
        layout: crate::AbiLayout,
    },
    /// Helper version or dense entry count differs from this manifest schema.
    HelperRequirement {
        /// Catalog version owned by this crate.
        expected_version: crate::AbiVersion,
        /// Encoded catalog version.
        actual_version: crate::AbiVersion,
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
