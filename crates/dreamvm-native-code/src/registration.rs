//! Passive plans and descriptors for entries retained by static linking.

use crate::{
    AbiHeader, AbiRequirement, AbiVersion, ArtifactAbiRequirements, ArtifactDimensions,
    ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactManifest, ArtifactMaterial,
    NativeFunctionIdentity,
};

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

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::parse_beam;

    use super::*;
    use crate::{
        AbiKind, AbiLayout, AbiRequirement, ArtifactAbiRequirements, ArtifactCallConvention,
        ArtifactDefinition, ArtifactDefinitionLinkage, ArtifactDimensions, ArtifactMaterialKind,
        ArtifactObjectIdentity, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity,
        CpuProfile, Fingerprint, HELPER_CATALOG_VERSION, NativeFunctionIdentity,
        NativeFunctionRole, NativeHelper, PersistentArtifactKey, RuntimeIdentity, TargetSpec,
    };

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
}
