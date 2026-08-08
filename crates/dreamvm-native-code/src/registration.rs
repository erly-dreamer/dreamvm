//! Passive plans and descriptors for entries retained by static linking.

use std::fmt;

use dreamvm_loader::RawBeamSha256;

use crate::artifact::{ArtifactKeyPrefix, classify_artifact_key_prefix};
use crate::{
    AbiCompatibilityError, AbiHeader, AbiRequirement, AbiVersion, ArtifactAbiRequirements,
    ArtifactDimensionKind, ArtifactDimensions, ArtifactFunctionSymbol, ArtifactKeyDigest,
    ArtifactManifest, ArtifactManifestDecodeLimits, ArtifactManifestError, ArtifactMaterial,
    Fingerprint, NativeEntry, NativeFunctionIdentity, PersistentArtifactKey,
};

/// Immutable runtime inventory axis that made a source-addressed candidate stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeFingerprintKind {
    /// Dense callable BIF inventory consumed by lowering.
    BifAbi,
}

/// Why a source-addressed retained artifact is unavailable to native selection.
///
/// These conditions do not invalidate the BEAM source and do not authorize a
/// partial native binding. Callers continue with their ordinary dynamic tier
/// policy or the interpreter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateFallback {
    /// The persistent key predates or otherwise cannot name an exact product.
    InactiveKeyEncoding {
        /// Encoding version found after the stable key magic.
        encoding_version: u16,
    },
    /// The key names no executable product selected by this runtime.
    UnsupportedProduct {
        /// Unrecognized key-v2 product discriminant.
        discriminant: u8,
    },
    /// One complete key dimension differs from the selected provider tuple.
    DimensionMismatch {
        /// First differing axis in canonical key order.
        kind: ArtifactDimensionKind,
    },
    /// The concrete runtime cannot satisfy one manifest provider requirement.
    ProviderIncompatible {
        /// Fixed-size provider incompatibility.
        reason: ArtifactProviderCompatibilityError,
    },
    /// Retained source is not the callable generation selected by this hook.
    Generation {
        /// Raw BEAM generation named by the retained artifact.
        artifact: RawBeamSha256,
        /// Committed current raw generation, or `None` for staged/synthetic code.
        current: Option<RawBeamSha256>,
    },
    /// An immutable runtime inventory differs from the running provider.
    RuntimeFingerprint {
        /// Inventory axis that differs.
        kind: RuntimeFingerprintKind,
        /// Fingerprint recorded at lowering time.
        expected: Fingerprint,
        /// Fingerprint supplied by the running runtime.
        actual: Fingerprint,
    },
    /// The running BIF table is not a complete dense inventory.
    InvalidBifInventory {
        /// First missing dense entry.
        missing_index: usize,
    },
}

/// Why a concrete runtime provider cannot satisfy manifest-v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactProviderCompatibilityError {
    /// Runtime-context prefix is incompatible.
    RuntimeCtx(AbiCompatibilityError),
    /// Generation code-context prefix is incompatible.
    CodeCtx(AbiCompatibilityError),
    /// Call-scoped native-frame prefix is incompatible.
    NativeFrame(AbiCompatibilityError),
    /// Helper catalog version cannot satisfy the manifest minimum.
    HelperCatalog {
        /// Minimum catalog version required by generated text.
        required: AbiVersion,
        /// Catalog version supplied by this runtime.
        provided: AbiVersion,
    },
    /// Helper table is shorter than generated text requires.
    HelperCount {
        /// Dense helper entries required by generated text.
        required: u32,
        /// Dense helper entries supplied by this runtime.
        provided: u32,
    },
}

/// Complete current artifact dimensions and concrete runtime ABI providers.
///
/// Catalog admission compares every key dimension with this one tuple before
/// applying manifest-v1's provider-prefix checks. The fields are private so a
/// caller cannot partially update the current schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticArtifactProvider {
    dimensions: ArtifactDimensions,
    runtime_ctx: AbiHeader,
    code_ctx: AbiHeader,
    native_frame: AbiHeader,
    helper_catalog: AbiVersion,
    helper_count: u32,
}

impl StaticArtifactProvider {
    /// Construct one complete provider tuple.
    pub const fn new(
        dimensions: ArtifactDimensions,
        runtime_ctx: AbiHeader,
        code_ctx: AbiHeader,
        native_frame: AbiHeader,
        helper_catalog: AbiVersion,
        helper_count: u32,
    ) -> Self {
        Self {
            dimensions,
            runtime_ctx,
            code_ctx,
            native_frame,
            helper_catalog,
            helper_count,
        }
    }

    /// Exact closed current key dimensions.
    pub const fn dimensions(&self) -> &ArtifactDimensions {
        &self.dimensions
    }

    /// Manifest requirements emitted by this exact provider.
    pub const fn requirements(&self) -> ArtifactAbiRequirements {
        ArtifactAbiRequirements::new(
            AbiRequirement {
                kind: self.runtime_ctx.kind(),
                minimum_version: self.runtime_ctx.version(),
                minimum_layout: self.runtime_ctx.layout(),
            },
            AbiRequirement {
                kind: self.code_ctx.kind(),
                minimum_version: self.code_ctx.version(),
                minimum_layout: self.code_ctx.layout(),
            },
            AbiRequirement {
                kind: self.native_frame.kind(),
                minimum_version: self.native_frame.version(),
                minimum_layout: self.native_frame.layout(),
            },
            self.helper_catalog,
            self.helper_count,
        )
    }

    fn check_requirements(
        &self,
        required: ArtifactAbiRequirements,
    ) -> Result<(), ArtifactProviderCompatibilityError> {
        self.runtime_ctx
            .check(required.runtime_ctx())
            .map_err(ArtifactProviderCompatibilityError::RuntimeCtx)?;
        self.code_ctx
            .check(required.code_ctx())
            .map_err(ArtifactProviderCompatibilityError::CodeCtx)?;
        self.native_frame
            .check(required.native_frame())
            .map_err(ArtifactProviderCompatibilityError::NativeFrame)?;
        if !self.helper_catalog.supports(required.helper_catalog()) {
            return Err(ArtifactProviderCompatibilityError::HelperCatalog {
                required: required.helper_catalog(),
                provided: self.helper_catalog,
            });
        }
        if self.helper_count < required.helper_count() {
            return Err(ArtifactProviderCompatibilityError::HelperCount {
                required: required.helper_count(),
                provided: self.helper_count,
            });
        }
        Ok(())
    }
}

/// Early catalog classification of one inert static registration.
#[derive(Debug)]
pub enum StaticArtifactCandidate<'a> {
    /// Exact current key-v2/product candidate, completely validated.
    Current(Box<ValidatedStaticArtifactRegistration<'a>>),
    /// Source-addressable candidate that must not enter static execution.
    Fallback {
        /// Exact raw BEAM source retained in the stable key prefix.
        beam: RawBeamSha256,
        /// Typed reason static selection is unavailable.
        reason: CandidateFallback,
    },
}

/// Version of the generated static-catalog linker-symbol encoding.
pub const STATIC_ARTIFACT_CATALOG_SYMBOL_ENCODING_VERSION: u8 = 1;

/// Stable ordinal of one entry within an artifact manifest.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactEntryOrdinal(u32);

impl ArtifactEntryOrdinal {
    /// Construct an ordinal assigned by the artifact emitter.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Stable ordinal of one material within its owning native definition.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtifactMaterialOrdinal(u32);

impl ArtifactMaterialOrdinal {
    /// Construct a dense ordinal assigned by the artifact emitter.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Return the stable integer representation.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// One catalog entry selected from a validated artifact manifest.
///
/// Static build glue uses the symbol to retain the matching object definition
/// and preserves the ordinal when constructing the linked runtime descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedStaticEntry {
    symbol: ArtifactFunctionSymbol,
    ordinal: ArtifactEntryOrdinal,
}

/// One serialized material selected from a validated artifact manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedStaticMaterial {
    definition: NativeFunctionIdentity,
    ordinal: ArtifactMaterialOrdinal,
    identity: ArtifactMaterial,
}

impl PlannedStaticMaterial {
    /// Definition whose dense code context owns this material.
    pub const fn definition(self) -> NativeFunctionIdentity {
        self.definition
    }

    /// Dense material ordinal within the owning definition.
    pub const fn ordinal(self) -> ArtifactMaterialOrdinal {
        self.ordinal
    }

    /// Exact canonical material identity recorded by the manifest.
    pub const fn identity(self) -> ArtifactMaterial {
        self.identity
    }

    /// Canonical linker symbol for the serialized material bytes.
    pub fn linker_name(self, artifact: ArtifactKeyDigest) -> String {
        self.identity
            .linker_name(artifact, self.definition, self.ordinal.get())
    }
}

impl PlannedStaticEntry {
    /// Canonical artifact-local linker symbol.
    pub const fn symbol(self) -> ArtifactFunctionSymbol {
        self.symbol
    }

    /// Dense entry ordinal assigned by the manifest.
    pub const fn ordinal(self) -> ArtifactEntryOrdinal {
        self.ordinal
    }
}

/// Deterministic static-link projection of one validated artifact manifest.
///
/// The projection contains values only. It gives generated build glue the
/// exact catalog symbols to retain without exposing internal implementation
/// bodies or rediscovering catalog membership from definition roles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaticArtifactRegistrationPlan {
    artifact: ArtifactKeyDigest,
    entries: Vec<PlannedStaticEntry>,
    materials: Vec<PlannedStaticMaterial>,
}

impl StaticArtifactRegistrationPlan {
    /// Project the callable catalog from a completely validated manifest.
    ///
    /// # Panics
    ///
    /// Panics if any one definition in `manifest` carries more than
    /// `u32::MAX` materials: the dense material ordinal (the position within
    /// `definition.materials()`) is converted to `u32` for
    /// [`ArtifactMaterialOrdinal`]. A manifest built through
    /// [`ArtifactManifest::decode`] cannot reach this (decode bounds the
    /// per-definition material count to
    /// `ArtifactManifestDecodeLimits::max_materials_per_definition`, whose
    /// default is 16,777,216); a manifest assembled directly via
    /// [`ArtifactManifest::try_new`] is not bound this way, since
    /// `validate()` only rejects an empty material, not an oversized count.
    pub fn from_manifest(manifest: &ArtifactManifest) -> Self {
        let artifact = manifest.artifact();
        let entries = manifest
            .definitions()
            .iter()
            .filter_map(|definition| {
                definition
                    .entry_ordinal()
                    .map(|ordinal| PlannedStaticEntry {
                        symbol: definition.symbol(artifact),
                        ordinal,
                    })
            })
            .collect();
        let materials = manifest
            .definitions()
            .iter()
            .flat_map(|definition| {
                definition
                    .materials()
                    .iter()
                    .copied()
                    .enumerate()
                    .map(|(ordinal, identity)| PlannedStaticMaterial {
                        definition: definition.identity(),
                        ordinal: ArtifactMaterialOrdinal::new(
                            u32::try_from(ordinal)
                                .expect("validated manifest material ordinal fits u32"),
                        ),
                        identity,
                    })
            })
            .collect();

        Self {
            artifact,
            entries,
            materials,
        }
    }

    /// Digest of the complete persistent artifact key.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Callable entries in canonical dense ordinal order.
    pub fn entries(&self) -> &[PlannedStaticEntry] {
        &self.entries
    }

    /// Serialized materials in canonical definition and dense ordinal order.
    pub fn materials(&self) -> &[PlannedStaticMaterial] {
        &self.materials
    }

    /// Render the canonical linker symbol for this artifact's catalog root.
    ///
    /// Generated build glue exports and retains this symbol so section garbage
    /// collection cannot discard the descriptor or its entry relocations.
    pub fn catalog_linker_name(&self) -> String {
        let mut name = String::with_capacity(80);
        name.push_str("dream_aot_c");
        push_hex_byte(&mut name, STATIC_ARTIFACT_CATALOG_SYMBOL_ENCODING_VERSION);
        name.push_str("_a");
        for &byte in self.artifact.as_bytes() {
            push_hex_byte(&mut name, byte);
        }
        name
    }
}

fn push_hex_byte(out: &mut String, byte: u8) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(char::from(HEX[usize::from(byte >> 4)]));
    out.push(char::from(HEX[usize::from(byte & 0x0f)]));
}

/// One statically linked native entry and its manifest ordinal.
///
/// The descriptor carries no `CodeCtx`: runtime binding constructs that
/// generation-specific context only after the matching BEAM generation has
/// committed.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct StaticEntryDescriptor {
    entry: NativeEntry,
    definition: NativeFunctionIdentity,
    ordinal: ArtifactEntryOrdinal,
}

impl StaticEntryDescriptor {
    /// Construct one inert linked-entry descriptor.
    pub const fn new(
        entry: NativeEntry,
        definition: NativeFunctionIdentity,
        ordinal: ArtifactEntryOrdinal,
    ) -> Self {
        Self {
            entry,
            definition,
            ordinal,
        }
    }

    /// Function retained in the executable's text.
    pub const fn entry(self) -> NativeEntry {
        self.entry
    }

    /// Exact manifest definition implemented by the retained function.
    pub const fn definition(self) -> NativeFunctionIdentity {
        self.definition
    }

    /// Dense catalog ordinal in the versioned artifact manifest.
    pub const fn ordinal(self) -> ArtifactEntryOrdinal {
        self.ordinal
    }
}

/// One statically linked canonical material blob.
///
/// The byte slice is the linked symbol's exact pointer and length. Definition
/// identity and ordinal locate the matching material record in the embedded
/// canonical manifest.
#[derive(Debug, Clone, Copy)]
pub struct StaticMaterialDescriptor {
    definition: NativeFunctionIdentity,
    ordinal: ArtifactMaterialOrdinal,
    bytes: &'static [u8],
}

impl StaticMaterialDescriptor {
    /// Construct one inert linked-material descriptor.
    pub const fn new(
        definition: NativeFunctionIdentity,
        ordinal: ArtifactMaterialOrdinal,
        bytes: &'static [u8],
    ) -> Self {
        Self {
            definition,
            ordinal,
            bytes,
        }
    }

    /// Definition whose dense code context owns this material.
    pub const fn definition(self) -> NativeFunctionIdentity {
        self.definition
    }

    /// Dense material ordinal within the owning definition.
    pub const fn ordinal(self) -> ArtifactMaterialOrdinal {
        self.ordinal
    }

    /// Exact linked symbol bytes.
    pub const fn bytes(self) -> &'static [u8] {
        self.bytes
    }
}

/// Inert catalog record for one linked artifact.
///
/// This type does not submit itself to a registry. Its embedded manifest and
/// linked material bytes must validate before a future runtime publisher can
/// consume the resulting [`ValidatedStaticArtifactRegistration`].
#[derive(Debug, Clone, Copy)]
pub struct StaticArtifactRegistration {
    artifact: ArtifactKeyDigest,
    manifest: &'static [u8],
    materials: &'static [StaticMaterialDescriptor],
    entries: &'static [StaticEntryDescriptor],
}

impl StaticArtifactRegistration {
    /// Construct one inert static registration.
    pub const fn new(
        artifact: ArtifactKeyDigest,
        manifest: &'static [u8],
        materials: &'static [StaticMaterialDescriptor],
        entries: &'static [StaticEntryDescriptor],
    ) -> Self {
        Self {
            artifact,
            manifest,
            materials,
            entries,
        }
    }

    /// Digest of the complete persistent artifact key.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Exact canonical manifest bytes embedded in the executable.
    pub const fn manifest_bytes(&self) -> &'static [u8] {
        self.manifest
    }

    /// Linked material descriptors in manifest order.
    pub const fn materials(&self) -> &'static [StaticMaterialDescriptor] {
        self.materials
    }

    /// Statically retained entries described by the artifact manifest.
    pub const fn entries(&self) -> &'static [StaticEntryDescriptor] {
        self.entries
    }

    /// Classify product availability before validating an exact-current claim.
    ///
    /// Key-v1 and unsupported-product candidates are read only through the
    /// stable magic/version/source prefix. Their remaining key, manifest,
    /// digest, and linked inventories are deliberately left untouched. Once a
    /// key claims the exact current product and selected dimensions, malformed
    /// canonical bytes or any descriptor disagreement remains a fatal
    /// validation error.
    ///
    /// # Errors
    ///
    /// Returns an exact-current structural, digest, or inventory error.
    pub fn classify(
        &self,
        provider: &StaticArtifactProvider,
    ) -> Result<StaticArtifactCandidate<'_>, StaticArtifactValidationError> {
        let limits = ArtifactManifestDecodeLimits::default();
        let key_bytes = ArtifactManifest::embedded_key_bytes(self.manifest, limits)
            .map_err(StaticArtifactValidationError::Manifest)?;
        match classify_artifact_key_prefix(key_bytes)
            .map_err(|source| StaticArtifactValidationError::Manifest(source.into()))?
        {
            ArtifactKeyPrefix::Inactive {
                beam,
                encoding_version,
            } => {
                return Ok(StaticArtifactCandidate::Fallback {
                    beam,
                    reason: CandidateFallback::InactiveKeyEncoding { encoding_version },
                });
            }
            ArtifactKeyPrefix::UnsupportedProduct { beam, discriminant } => {
                return Ok(StaticArtifactCandidate::Fallback {
                    beam,
                    reason: CandidateFallback::UnsupportedProduct { discriminant },
                });
            }
            ArtifactKeyPrefix::Current { .. } => {}
        }

        let key = PersistentArtifactKey::decode_canonical(key_bytes).map_err(|source| {
            StaticArtifactValidationError::Manifest(ArtifactManifestError::ArtifactKey(source))
        })?;
        let beam = key.beam();
        if let Some(kind) = key.dimensions().first_mismatch(provider.dimensions()) {
            return Ok(StaticArtifactCandidate::Fallback {
                beam,
                reason: CandidateFallback::DimensionMismatch { kind },
            });
        }

        let validated = self.validate()?;
        if let Err(reason) = provider.check_requirements(validated.manifest().abi()) {
            return Ok(StaticArtifactCandidate::Fallback {
                beam,
                reason: CandidateFallback::ProviderIncompatible { reason },
            });
        }
        Ok(StaticArtifactCandidate::Current(Box::new(validated)))
    }

    /// Decode the canonical manifest and verify every linked entry and material.
    ///
    /// # Errors
    ///
    /// Returns a typed error for a malformed manifest, an artifact mismatch,
    /// an incomplete or reordered entry or material inventory, or material
    /// bytes whose exact length or digest differs from the manifest.
    ///
    /// # Panics
    ///
    /// Never panics. The material-count check above the material loop
    /// guarantees `self.materials.len()` equals the total number of
    /// `definition.materials()` entries across `manifest.definitions()`, so
    /// `actual.next()` always yields a value for every iteration of the
    /// nested loop. The manifest comes from `ArtifactManifest::decode` a few
    /// lines above with `ArtifactManifestDecodeLimits::default()`
    /// (16,777,216 materials per definition), so each material's dense
    /// ordinal always fits in `u32`.
    pub fn validate(
        &self,
    ) -> Result<ValidatedStaticArtifactRegistration<'_>, StaticArtifactValidationError> {
        let manifest =
            ArtifactManifest::decode(self.manifest, ArtifactManifestDecodeLimits::default())
                .map_err(StaticArtifactValidationError::Manifest)?;
        let actual_artifact = manifest.artifact();
        if actual_artifact != self.artifact {
            return Err(StaticArtifactValidationError::Artifact {
                expected: self.artifact,
                actual: actual_artifact,
            });
        }

        let expected_entries: Vec<_> = manifest
            .definitions()
            .iter()
            .filter_map(|definition| {
                definition
                    .entry_ordinal()
                    .map(|ordinal| (definition.identity(), ordinal))
            })
            .collect();
        if self.entries.len() != expected_entries.len() {
            return Err(StaticArtifactValidationError::EntryCount {
                expected: expected_entries.len(),
                actual: self.entries.len(),
            });
        }
        for (descriptor, (expected_definition, expected_ordinal)) in
            self.entries.iter().zip(expected_entries)
        {
            if descriptor.definition != expected_definition
                || descriptor.ordinal != expected_ordinal
            {
                return Err(StaticArtifactValidationError::EntryLocation {
                    expected_definition,
                    expected_ordinal,
                    actual_definition: descriptor.definition,
                    actual_ordinal: descriptor.ordinal,
                });
            }
        }

        let expected_count = manifest
            .definitions()
            .iter()
            .map(|definition| definition.materials().len())
            .sum();
        if self.materials.len() != expected_count {
            return Err(StaticArtifactValidationError::MaterialCount {
                expected: expected_count,
                actual: self.materials.len(),
            });
        }

        let mut actual = self.materials.iter();
        for definition in manifest.definitions() {
            for (ordinal, identity) in definition.materials().iter().copied().enumerate() {
                let descriptor = actual
                    .next()
                    .expect("material count is checked before identity validation");
                let expected_ordinal = ArtifactMaterialOrdinal::new(
                    u32::try_from(ordinal).expect("validated manifest material ordinal fits u32"),
                );
                if descriptor.definition != definition.identity()
                    || descriptor.ordinal != expected_ordinal
                {
                    return Err(StaticArtifactValidationError::MaterialLocation {
                        expected_definition: definition.identity(),
                        expected_ordinal,
                        actual_definition: descriptor.definition,
                        actual_ordinal: descriptor.ordinal,
                    });
                }
                identity
                    .validate_bytes(descriptor.bytes)
                    .map_err(|source| StaticArtifactValidationError::MaterialIdentity {
                        definition: descriptor.definition,
                        ordinal: descriptor.ordinal,
                        source,
                    })?;
            }
        }

        Ok(ValidatedStaticArtifactRegistration {
            registration: self,
            manifest,
        })
    }
}

/// A static registration whose embedded manifest and linked materials match.
#[derive(Debug)]
pub struct ValidatedStaticArtifactRegistration<'a> {
    registration: &'a StaticArtifactRegistration,
    manifest: ArtifactManifest,
}

impl ValidatedStaticArtifactRegistration<'_> {
    /// Validated inert registration.
    pub const fn registration(&self) -> &StaticArtifactRegistration {
        self.registration
    }

    /// Decoded canonical manifest owned by this validation result.
    pub const fn manifest(&self) -> &ArtifactManifest {
        &self.manifest
    }
}

/// Why an inert static registration cannot be admitted for publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StaticArtifactValidationError {
    /// Embedded bytes are not one exact canonical artifact manifest.
    Manifest(ArtifactManifestError),
    /// The descriptor names a different persistent artifact key.
    Artifact {
        /// Digest named by the descriptor.
        expected: ArtifactKeyDigest,
        /// Digest decoded from the embedded manifest.
        actual: ArtifactKeyDigest,
    },
    /// The linked catalog entry inventory is incomplete or has extra records.
    EntryCount {
        /// Number of catalog entries described by the manifest.
        expected: usize,
        /// Number of linked entry descriptors.
        actual: usize,
    },
    /// A linked entry appears at the wrong definition or dense ordinal.
    EntryLocation {
        /// Definition required by the manifest.
        expected_definition: NativeFunctionIdentity,
        /// Dense ordinal required by the manifest.
        expected_ordinal: ArtifactEntryOrdinal,
        /// Definition carried by the descriptor.
        actual_definition: NativeFunctionIdentity,
        /// Dense ordinal carried by the descriptor.
        actual_ordinal: ArtifactEntryOrdinal,
    },
    /// The linked material inventory is incomplete or has extra records.
    MaterialCount {
        /// Number of materials described by the manifest.
        expected: usize,
        /// Number of linked material descriptors.
        actual: usize,
    },
    /// A linked blob appears at the wrong definition or dense ordinal.
    MaterialLocation {
        /// Definition required by the manifest.
        expected_definition: NativeFunctionIdentity,
        /// Dense ordinal required by the manifest.
        expected_ordinal: ArtifactMaterialOrdinal,
        /// Definition carried by the descriptor.
        actual_definition: NativeFunctionIdentity,
        /// Dense ordinal carried by the descriptor.
        actual_ordinal: ArtifactMaterialOrdinal,
    },
    /// Linked material bytes do not match their manifest identity.
    MaterialIdentity {
        /// Definition owning the material.
        definition: NativeFunctionIdentity,
        /// Dense material ordinal.
        ordinal: ArtifactMaterialOrdinal,
        /// Exact length or digest mismatch.
        source: ArtifactManifestError,
    },
}

impl fmt::Display for StaticArtifactValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "invalid static artifact registration: {self:?}")
    }
}

impl std::error::Error for StaticArtifactValidationError {}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::parse_beam;

    use super::*;
    use crate::{
        AbiKind, AbiLayout, AbiRequirement, ArtifactAbiRequirements, ArtifactCallConvention,
        ArtifactDefinition, ArtifactDefinitionLinkage, ArtifactDimensions, ArtifactMaterialKind,
        ArtifactObjectIdentity, ArtifactSchemaVersions, CodeCtx, CodegenPolicy, CompilerIdentity,
        CpuProfile, Fingerprint, HELPER_CATALOG_VERSION, NativeFrame, NativeFunctionIdentity,
        NativeFunctionRole, NativeHelper, PersistentArtifactKey, RuntimeIdentity, TargetSpec,
    };

    extern "C" fn inert_entry(_frame: *mut NativeFrame, _code: *const CodeCtx) -> u64 {
        0
    }

    static ENTRIES: &[StaticEntryDescriptor] = &[StaticEntryDescriptor::new(
        inert_entry,
        NativeFunctionIdentity::new(3, NativeFunctionRole::Entry),
        ArtifactEntryOrdinal::new(7),
    )];
    static REGISTRATION: StaticArtifactRegistration = StaticArtifactRegistration::new(
        ArtifactKeyDigest::new([0x55; 32]),
        b"not a manifest",
        &[],
        ENTRIES,
    );

    #[test]
    fn descriptors_are_passive_values() {
        assert_eq!(REGISTRATION.artifact().as_bytes(), &[0x55; 32]);
        assert_eq!(REGISTRATION.entries().len(), 1);
        assert_eq!(REGISTRATION.entries()[0].ordinal().get(), 7);
        assert_eq!(REGISTRATION.entries()[0].definition().entry_label(), 3);
        assert!(REGISTRATION.materials().is_empty());
        assert_eq!(REGISTRATION.manifest_bytes(), b"not a manifest");
        assert_eq!(core::mem::size_of::<ArtifactEntryOrdinal>(), 4);
        assert_eq!(core::mem::size_of::<ArtifactMaterialOrdinal>(), 4);
        assert_eq!(core::mem::offset_of!(StaticEntryDescriptor, entry), 0);
    }

    fn manifest() -> ArtifactManifest {
        let source = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("committed factorial fixture parses")
            .source_identity;
        let key = PersistentArtifactKey::try_new(
            source,
            ArtifactDimensions {
                product: crate::NativeExecutionProduct::LegacyOwningAbi12,
                schemas: ArtifactSchemaVersions::new(
                    crate::ARTIFACT_MANIFEST_ENCODING_VERSION,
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
                    runtime_archives: BTreeMap::new(),
                    features: BTreeSet::new(),
                    capabilities: BTreeSet::new(),
                    helper_abi: crate::helper_abi_fingerprint(),
                    bif_abi: Fingerprint::new([0x22; 32]),
                },
            },
        )
        .expect("raw fixture has a persistent key");
        let version = crate::NativeExecutionProduct::LegacyOwningAbi12.abi_version();
        let abi = ArtifactAbiRequirements::new(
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
        );
        let internal = NativeFunctionIdentity::new(1, NativeFunctionRole::TailBody);
        let second = NativeFunctionIdentity::new(9, NativeFunctionRole::Entry);
        let first = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);

        ArtifactManifest::try_new(
            key,
            ArtifactObjectIdentity::from_bytes(b"object"),
            abi,
            vec![
                ArtifactDefinition::new(
                    second,
                    ArtifactDefinitionLinkage::CatalogEntry,
                    ArtifactCallConvention::SystemV,
                    8,
                    Vec::new(),
                    Vec::new(),
                ),
                ArtifactDefinition::new(
                    internal,
                    ArtifactDefinitionLinkage::InternalBody,
                    ArtifactCallConvention::Tail,
                    8,
                    Vec::new(),
                    Vec::new(),
                ),
                ArtifactDefinition::new(
                    first,
                    ArtifactDefinitionLinkage::CatalogEntry,
                    ArtifactCallConvention::SystemV,
                    8,
                    Vec::new(),
                    vec![ArtifactMaterial::from_bytes(
                        ArtifactMaterialKind::LiteralEtf,
                        b"canonical material",
                    )],
                ),
            ],
            Vec::new(),
            Vec::new(),
        )
        .expect("test manifest is complete")
    }

    fn provider(manifest: &ArtifactManifest) -> StaticArtifactProvider {
        let abi = manifest.abi();
        let header = |requirement: AbiRequirement| {
            AbiHeader::new(
                requirement.kind,
                requirement.minimum_version,
                requirement.minimum_layout,
            )
        };
        StaticArtifactProvider::new(
            manifest.key().dimensions().clone(),
            header(abi.runtime_ctx()),
            header(abi.code_ctx()),
            header(abi.native_frame()),
            abi.helper_catalog(),
            abi.helper_count(),
        )
    }

    #[test]
    fn registration_plan_projects_only_canonical_catalog_entries() {
        let manifest = manifest();
        let plan = StaticArtifactRegistrationPlan::from_manifest(&manifest);

        assert_eq!(plan.artifact(), manifest.artifact());
        assert_eq!(plan.entries().len(), 2);
        assert_eq!(plan.materials().len(), 1);
        assert_eq!(plan.materials()[0].definition().entry_label(), 2);
        assert_eq!(plan.materials()[0].ordinal().get(), 0);
        assert_eq!(
            plan.materials()[0].linker_name(plan.artifact()),
            plan.materials()[0].identity().linker_name(
                plan.artifact(),
                plan.materials()[0].definition(),
                0,
            )
        );
        for (expected, entry) in plan.entries().iter().enumerate() {
            assert_eq!(entry.ordinal().get(), expected as u32);
            assert_eq!(entry.symbol().artifact(), manifest.artifact());
        }
        assert_eq!(plan.entries()[0].symbol().function().entry_label(), 2);
        assert_eq!(plan.entries()[1].symbol().function().entry_label(), 9);
        assert_eq!(
            plan.catalog_linker_name(),
            format!("dream_aot_c01_a{}", manifest.artifact())
        );
    }

    fn registration_with_material(
        manifest: &ArtifactManifest,
        definition: NativeFunctionIdentity,
        ordinal: ArtifactMaterialOrdinal,
        bytes: &'static [u8],
    ) -> StaticArtifactRegistration {
        let manifest_bytes = Box::leak(manifest.canonical_bytes().into_boxed_slice());
        let materials = Box::leak(
            vec![StaticMaterialDescriptor::new(definition, ordinal, bytes)].into_boxed_slice(),
        );
        let entries = static_entry_descriptors(manifest);
        StaticArtifactRegistration::new(manifest.artifact(), manifest_bytes, materials, entries)
    }

    fn static_entry_descriptors(manifest: &ArtifactManifest) -> &'static [StaticEntryDescriptor] {
        let plan = StaticArtifactRegistrationPlan::from_manifest(manifest);
        Box::leak(
            plan.entries()
                .iter()
                .map(|entry| {
                    StaticEntryDescriptor::new(
                        inert_entry,
                        entry.symbol().function(),
                        entry.ordinal(),
                    )
                })
                .collect::<Vec<_>>()
                .into_boxed_slice(),
        )
    }

    fn manifest_with_dimensions(
        base: &ArtifactManifest,
        dimensions: ArtifactDimensions,
    ) -> ArtifactManifest {
        let key = PersistentArtifactKey::try_new(
            dreamvm_loader::BeamSourceIdentity::RawBeam(base.key().beam()),
            dimensions,
        )
        .expect("raw fixture source remains persistent");
        ArtifactManifest::try_new(
            key,
            base.object(),
            base.abi(),
            base.definitions().to_vec(),
            base.rejected_entries().to_vec(),
            base.relocations().to_vec(),
        )
        .expect("candidate dimensions preserve the structural manifest")
    }

    fn dimension_fallback(
        base: &ArtifactManifest,
        provider: &StaticArtifactProvider,
        dimensions: ArtifactDimensions,
    ) -> CandidateFallback {
        const MANIFEST_KEY_LEN_OFFSET: usize = 8 + 4 + 4;
        const MANIFEST_KEY_OFFSET: usize = MANIFEST_KEY_LEN_OFFSET + 8;
        let key = PersistentArtifactKey::try_new(
            dreamvm_loader::BeamSourceIdentity::RawBeam(base.key().beam()),
            dimensions,
        )
        .expect("raw fixture source remains persistent");
        let key_bytes = key.canonical_bytes();
        let base_bytes = base.canonical_bytes();
        let old_key_len = u64::from_le_bytes(
            base_bytes[MANIFEST_KEY_LEN_OFFSET..MANIFEST_KEY_OFFSET]
                .try_into()
                .expect("manifest key length field"),
        ) as usize;
        let mut bytes = Vec::with_capacity(base_bytes.len() - old_key_len + key_bytes.len());
        bytes.extend_from_slice(&base_bytes[..MANIFEST_KEY_LEN_OFFSET]);
        bytes.extend_from_slice(&(key_bytes.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&key_bytes);
        bytes.extend_from_slice(&base_bytes[MANIFEST_KEY_OFFSET + old_key_len..]);
        let registration = StaticArtifactRegistration::new(
            key.digest(),
            Box::leak(bytes.into_boxed_slice()),
            &[],
            &[],
        );
        match registration.classify(provider) {
            Ok(StaticArtifactCandidate::Fallback { reason, .. }) => reason,
            other => panic!("stale dimensions must be candidate fallback, got {other:?}"),
        }
    }

    fn assert_dimension_fallback(
        base: &ArtifactManifest,
        provider: &StaticArtifactProvider,
        dimensions: ArtifactDimensions,
        expected: ArtifactDimensionKind,
    ) {
        assert_eq!(
            dimension_fallback(base, provider, dimensions),
            CandidateFallback::DimensionMismatch { kind: expected }
        );
    }

    #[test]
    fn classification_leaves_inactive_and_unsupported_products_untouched() {
        const MANIFEST_KEY_OFFSET: usize = 8 + 4 + 4 + 8;
        const KEY_VERSION_OFFSET: usize = 8;
        const KEY_PRODUCT_OFFSET: usize = 8 + 2 + 32;

        let manifest = manifest();
        let provider = provider(&manifest);
        let beam = manifest.key().beam();
        let canonical = manifest.canonical_bytes();

        let mut key_v1 = canonical.clone();
        key_v1[MANIFEST_KEY_OFFSET + KEY_VERSION_OFFSET
            ..MANIFEST_KEY_OFFSET + KEY_VERSION_OFFSET + 2]
            .copy_from_slice(&1_u16.to_le_bytes());
        *key_v1.last_mut().expect("manifest has a tail") ^= 0xff;
        let key_v1 = StaticArtifactRegistration::new(
            ArtifactKeyDigest::new([0xee; 32]),
            Box::leak(key_v1.into_boxed_slice()),
            &[],
            &[],
        );
        assert!(matches!(
            key_v1.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                beam: actual,
                reason: CandidateFallback::InactiveKeyEncoding {
                    encoding_version: 1
                },
            }) if actual == beam
        ));

        let mut unsupported = canonical;
        unsupported[MANIFEST_KEY_OFFSET + KEY_PRODUCT_OFFSET] = 0xfe;
        *unsupported.last_mut().expect("manifest has a tail") ^= 0xff;
        let unsupported = StaticArtifactRegistration::new(
            ArtifactKeyDigest::new([0xdd; 32]),
            Box::leak(unsupported.into_boxed_slice()),
            &[],
            &[],
        );
        assert!(matches!(
            unsupported.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                beam: actual,
                reason: CandidateFallback::UnsupportedProduct { discriminant: 0xfe },
            }) if actual == beam
        ));
    }

    #[test]
    fn classification_types_stale_closed_dimensions() {
        let base = manifest();
        let provider = provider(&base);
        let material = StaticArtifactRegistrationPlan::from_manifest(&base).materials()[0];

        let mut dimensions = base.key().dimensions().clone();
        dimensions.target.triple = "aarch64-unknown-linux-gnu".to_owned();
        let stale_target = manifest_with_dimensions(&base, dimensions);
        let stale_target = registration_with_material(
            &stale_target,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            stale_target.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::DimensionMismatch {
                    kind: ArtifactDimensionKind::TargetTriple,
                },
                ..
            })
        ));

        let mut dimensions = base.key().dimensions().clone();
        dimensions.compiler.backend = "another-backend".to_owned();
        let stale_compiler = manifest_with_dimensions(&base, dimensions);
        let stale_compiler = registration_with_material(
            &stale_compiler,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            stale_compiler.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::DimensionMismatch {
                    kind: ArtifactDimensionKind::CompilerBackend,
                },
                ..
            })
        ));

        let mut dimensions = base.key().dimensions().clone();
        dimensions.codegen.optimization_level = "none".to_owned();
        let stale_codegen = manifest_with_dimensions(&base, dimensions);
        let stale_codegen = registration_with_material(
            &stale_codegen,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            stale_codegen.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::DimensionMismatch {
                    kind: ArtifactDimensionKind::CodegenOptimizationLevel,
                },
                ..
            })
        ));

        let mut dimensions = base.key().dimensions().clone();
        dimensions.runtime.helper_abi = Fingerprint::new([0xaa; 32]);
        let stale_runtime = manifest_with_dimensions(&base, dimensions);
        let stale_runtime = registration_with_material(
            &stale_runtime,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            stale_runtime.classify(&provider),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::DimensionMismatch {
                    kind: ArtifactDimensionKind::RuntimeHelperAbi,
                },
                ..
            })
        ));
    }

    #[test]
    fn classification_checks_every_schema_compiler_and_runtime_axis() {
        let base = manifest();
        let provider = provider(&base);
        macro_rules! check {
            ($kind:expr, $dimensions:ident, $body:block) => {{
                let mut $dimensions = base.key().dimensions().clone();
                $body
                assert_dimension_fallback(&base, &provider, $dimensions, $kind);
            }};
        }

        let schemas = base.key().dimensions().schemas;
        check!(ArtifactDimensionKind::ManifestSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest() + 1,
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::LoweringSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering() + 1,
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::HelperSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper() + 1,
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::DispatchSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch() + 1,
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::AdmissionSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission() + 1,
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::DeoptSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt() + 1,
                schemas.continuation(),
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::ContinuationSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation() + 1,
                schemas.cost(),
            );
        });
        check!(ArtifactDimensionKind::CostSchema, dimensions, {
            dimensions.schemas = ArtifactSchemaVersions::new(
                schemas.manifest(),
                schemas.lowering(),
                schemas.helper(),
                schemas.dispatch(),
                schemas.admission(),
                schemas.deopt(),
                schemas.continuation(),
                schemas.cost() + 1,
            );
        });

        check!(ArtifactDimensionKind::CompilerBackend, dimensions, {
            dimensions.compiler.backend.push_str("-stale");
        });
        check!(ArtifactDimensionKind::CompilerVersion, dimensions, {
            dimensions.compiler.version.push_str("-stale");
        });
        check!(ArtifactDimensionKind::CompilerSharedFlags, dimensions, {
            dimensions
                .compiler
                .shared_flags
                .insert("stale".to_owned(), "true".to_owned());
        });

        check!(ArtifactDimensionKind::RuntimeOtpRelease, dimensions, {
            dimensions.runtime.otp_release.push_str("-stale");
        });
        check!(ArtifactDimensionKind::RuntimeProfile, dimensions, {
            dimensions.runtime.runtime_profile.push_str("-stale");
        });
        check!(ArtifactDimensionKind::RuntimeArchives, dimensions, {
            dimensions
                .runtime
                .runtime_archives
                .insert("stale".to_owned(), Fingerprint::new([0x31; 32]));
        });
        check!(ArtifactDimensionKind::RuntimeFeatures, dimensions, {
            dimensions.runtime.features.insert("stale".to_owned());
        });
        check!(ArtifactDimensionKind::RuntimeCapabilities, dimensions, {
            dimensions.runtime.capabilities.insert("stale".to_owned());
        });
        check!(ArtifactDimensionKind::RuntimeHelperAbi, dimensions, {
            dimensions.runtime.helper_abi = Fingerprint::new([0x32; 32]);
        });
        check!(ArtifactDimensionKind::RuntimeBifAbi, dimensions, {
            dimensions.runtime.bif_abi = Fingerprint::new([0x33; 32]);
        });
    }

    #[test]
    fn provider_prefixes_reject_undersized_and_mismatched_layouts_but_accept_extensions() {
        let manifest = manifest();
        let material = StaticArtifactRegistrationPlan::from_manifest(&manifest).materials()[0];
        let registration = registration_with_material(
            &manifest,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        let required = manifest.abi();

        let mut undersized = provider(&manifest);
        let runtime = required.runtime_ctx();
        undersized.runtime_ctx = AbiHeader::new(
            runtime.kind,
            runtime.minimum_version,
            AbiLayout::new(
                runtime.minimum_layout.size() - 1,
                runtime.minimum_layout.align(),
            ),
        );
        assert!(matches!(
            registration.classify(&undersized),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::ProviderIncompatible {
                    reason: ArtifactProviderCompatibilityError::RuntimeCtx(
                        AbiCompatibilityError::Layout { .. }
                    ),
                },
                ..
            })
        ));

        let mut wrong_kind = provider(&manifest);
        let code = required.code_ctx();
        wrong_kind.code_ctx = AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            code.minimum_version,
            code.minimum_layout,
        );
        assert!(matches!(
            registration.classify(&wrong_kind),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::ProviderIncompatible {
                    reason: ArtifactProviderCompatibilityError::CodeCtx(
                        AbiCompatibilityError::Kind { .. }
                    ),
                },
                ..
            })
        ));

        let mut wrong_version = provider(&manifest);
        let frame = required.native_frame();
        wrong_version.native_frame = AbiHeader::new(
            frame.kind,
            AbiVersion::new(frame.minimum_version.major() + 1, 0),
            frame.minimum_layout,
        );
        assert!(matches!(
            registration.classify(&wrong_version),
            Ok(StaticArtifactCandidate::Fallback {
                reason: CandidateFallback::ProviderIncompatible {
                    reason: ArtifactProviderCompatibilityError::NativeFrame(
                        AbiCompatibilityError::Version { .. }
                    ),
                },
                ..
            })
        ));

        let mut extended = provider(&manifest);
        extended.runtime_ctx = AbiHeader::new(
            runtime.kind,
            AbiVersion::new(
                runtime.minimum_version.major(),
                runtime.minimum_version.minor() + 1,
            ),
            AbiLayout::new(
                runtime.minimum_layout.size() + 64,
                runtime.minimum_layout.align() * 2,
            ),
        );
        extended.code_ctx = AbiHeader::new(
            code.kind,
            AbiVersion::new(
                code.minimum_version.major(),
                code.minimum_version.minor() + 1,
            ),
            AbiLayout::new(
                code.minimum_layout.size() + 64,
                code.minimum_layout.align() * 2,
            ),
        );
        extended.native_frame = AbiHeader::new(
            frame.kind,
            AbiVersion::new(
                frame.minimum_version.major(),
                frame.minimum_version.minor() + 1,
            ),
            AbiLayout::new(
                frame.minimum_layout.size() + 64,
                frame.minimum_layout.align() * 2,
            ),
        );
        extended.helper_catalog = AbiVersion::new(
            required.helper_catalog().major(),
            required.helper_catalog().minor() + 1,
        );
        extended.helper_count = required.helper_count() + 1;
        assert!(matches!(
            registration.classify(&extended),
            Ok(StaticArtifactCandidate::Current(_))
        ));
    }

    #[test]
    fn hostile_dimension_payloads_collapse_to_fixed_size_per_hook_function() {
        const HOOKS: usize = 64;
        const FUNCTIONS_PER_HOOK: usize = 64;

        assert!(!core::mem::needs_drop::<CandidateFallback>());
        assert!(core::mem::size_of::<CandidateFallback>() <= 128);

        let base = manifest();
        let provider = provider(&base);
        let mut dimensions = base.key().dimensions().clone();
        dimensions.target.triple = "x".repeat(512 * 1024);
        let target_reason = dimension_fallback(&base, &provider, dimensions);
        assert_eq!(
            target_reason,
            CandidateFallback::DimensionMismatch {
                kind: ArtifactDimensionKind::TargetTriple,
            }
        );

        let mut dimensions = base.key().dimensions().clone();
        dimensions.target.isa_flags = (0..4096)
            .map(|index| (format!("hostile-flag-{index:04}"), "x".repeat(64)))
            .collect();
        let map_reason = dimension_fallback(&base, &provider, dimensions);
        assert_eq!(
            map_reason,
            CandidateFallback::DimensionMismatch {
                kind: ArtifactDimensionKind::TargetIsaFlags,
            }
        );

        let retained = [target_reason, map_reason]
            .into_iter()
            .cycle()
            .take(HOOKS * FUNCTIONS_PER_HOOK)
            .collect::<Vec<_>>();
        assert_eq!(
            core::mem::size_of_val(retained.as_slice()),
            retained.len() * core::mem::size_of::<CandidateFallback>()
        );
    }

    #[test]
    fn classification_keeps_exact_current_malformed_and_digest_errors_fatal() {
        let manifest = manifest();
        let provider = provider(&manifest);
        let material = StaticArtifactRegistrationPlan::from_manifest(&manifest).materials()[0];
        let valid = registration_with_material(
            &manifest,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            valid.classify(&provider),
            Ok(StaticArtifactCandidate::Current(_))
        ));

        let bytes = valid.manifest_bytes();
        let key_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
        let malformed = StaticArtifactRegistration::new(
            manifest.artifact(),
            Box::leak(bytes[..24 + key_len].to_vec().into_boxed_slice()),
            &[],
            &[],
        );
        assert!(matches!(
            malformed.classify(&provider),
            Err(StaticArtifactValidationError::Manifest(
                ArtifactManifestError::Truncated
            ))
        ));

        let digest_invalid = StaticArtifactRegistration::new(
            ArtifactKeyDigest::new([0xcc; 32]),
            valid.manifest_bytes(),
            valid.materials(),
            valid.entries(),
        );
        assert!(matches!(
            digest_invalid.classify(&provider),
            Err(StaticArtifactValidationError::Artifact { .. })
        ));

        let inventory_invalid = StaticArtifactRegistration::new(
            manifest.artifact(),
            valid.manifest_bytes(),
            valid.materials(),
            &[],
        );
        assert!(matches!(
            inventory_invalid.classify(&provider),
            Err(StaticArtifactValidationError::EntryCount {
                expected: 2,
                actual: 0,
            })
        ));
    }

    #[test]
    fn classification_checks_embedded_key_bounds_before_slicing() {
        let manifest = manifest();
        let provider = provider(&manifest);
        let mut bytes = manifest.canonical_bytes();
        bytes[16..24].copy_from_slice(&(16_u64 * 1024 * 1024 + 1).to_le_bytes());
        let registration = StaticArtifactRegistration::new(
            ArtifactKeyDigest::new([0xbb; 32]),
            Box::leak(bytes.into_boxed_slice()),
            &[],
            &[],
        );
        assert!(matches!(
            registration.classify(&provider),
            Err(StaticArtifactValidationError::Manifest(
                ArtifactManifestError::Limit {
                    what: "persistent artifact key bytes",
                    actual: 16_777_217,
                    limit: 16_777_216,
                }
            ))
        ));
    }

    #[test]
    fn validation_decodes_manifest_and_checks_exact_material_identity() {
        let manifest = manifest();
        let material = StaticArtifactRegistrationPlan::from_manifest(&manifest).materials()[0];
        let registration = registration_with_material(
            &manifest,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );

        let validated = registration.validate().expect("exact material validates");
        assert_eq!(validated.manifest(), &manifest);
        assert_eq!(validated.registration().artifact(), manifest.artifact());

        let wrong_location = registration_with_material(
            &manifest,
            NativeFunctionIdentity::new(99, NativeFunctionRole::Entry),
            material.ordinal(),
            b"canonical material",
        );
        assert!(matches!(
            wrong_location.validate(),
            Err(StaticArtifactValidationError::MaterialLocation { .. })
        ));

        let wrong_bytes = registration_with_material(
            &manifest,
            material.definition(),
            material.ordinal(),
            b"changed material",
        );
        assert!(matches!(
            wrong_bytes.validate(),
            Err(StaticArtifactValidationError::MaterialIdentity { .. })
        ));

        let malformed = StaticArtifactRegistration::new(
            manifest.artifact(),
            b"not a manifest",
            registration.materials(),
            registration.entries(),
        );
        assert!(matches!(
            malformed.validate(),
            Err(StaticArtifactValidationError::Manifest(_))
        ));
    }

    #[test]
    fn validation_rejects_incomplete_reordered_or_wrong_ordinal_entries() {
        let manifest = manifest();
        let material = StaticArtifactRegistrationPlan::from_manifest(&manifest).materials()[0];
        let valid = registration_with_material(
            &manifest,
            material.definition(),
            material.ordinal(),
            b"canonical material",
        );

        let missing = StaticArtifactRegistration::new(
            manifest.artifact(),
            valid.manifest_bytes(),
            valid.materials(),
            &[],
        );
        assert_eq!(
            missing.validate().unwrap_err(),
            StaticArtifactValidationError::EntryCount {
                expected: 2,
                actual: 0,
            }
        );

        let entries = valid.entries();
        let reordered = Box::leak(
            vec![
                StaticEntryDescriptor::new(
                    entries[1].entry(),
                    entries[1].definition(),
                    entries[1].ordinal(),
                ),
                StaticEntryDescriptor::new(
                    entries[0].entry(),
                    entries[0].definition(),
                    entries[0].ordinal(),
                ),
            ]
            .into_boxed_slice(),
        );
        let reordered = StaticArtifactRegistration::new(
            manifest.artifact(),
            valid.manifest_bytes(),
            valid.materials(),
            reordered,
        );
        assert!(matches!(
            reordered.validate(),
            Err(StaticArtifactValidationError::EntryLocation {
                expected_definition,
                expected_ordinal,
                actual_definition,
                actual_ordinal,
            }) if expected_definition == entries[0].definition()
                && expected_ordinal == entries[0].ordinal()
                && actual_definition == entries[1].definition()
                && actual_ordinal == entries[1].ordinal()
        ));

        let wrong_ordinal = Box::leak(
            vec![
                StaticEntryDescriptor::new(
                    entries[0].entry(),
                    entries[0].definition(),
                    ArtifactEntryOrdinal::new(99),
                ),
                entries[1],
            ]
            .into_boxed_slice(),
        );
        let wrong_ordinal = StaticArtifactRegistration::new(
            manifest.artifact(),
            valid.manifest_bytes(),
            valid.materials(),
            wrong_ordinal,
        );
        assert!(matches!(
            wrong_ordinal.validate(),
            Err(StaticArtifactValidationError::EntryLocation {
                expected_ordinal,
                actual_ordinal,
                ..
            }) if expected_ordinal.get() == 0 && actual_ordinal.get() == 99
        ));
    }
}
