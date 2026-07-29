//! Passive plans and descriptors for entries retained by static linking.

use crate::{ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactManifest, NativeEntry};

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

/// One catalog entry selected from a validated artifact manifest.
///
/// Static build glue uses the symbol to retain the matching object definition
/// and preserves the ordinal when constructing the linked runtime descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlannedStaticEntry {
    symbol: ArtifactFunctionSymbol,
    ordinal: ArtifactEntryOrdinal,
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
}

impl StaticArtifactRegistrationPlan {
    /// Project the callable catalog from a completely validated manifest.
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

        Self { artifact, entries }
    }

    /// Digest of the complete persistent artifact key.
    pub const fn artifact(&self) -> ArtifactKeyDigest {
        self.artifact
    }

    /// Callable entries in canonical dense ordinal order.
    pub fn entries(&self) -> &[PlannedStaticEntry] {
        &self.entries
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
    /// Function retained in the executable's text.
    pub entry: NativeEntry,
    /// Entry ordinal in the versioned artifact manifest.
    pub ordinal: ArtifactEntryOrdinal,
}

/// Inert catalog record for one linked artifact.
///
/// This type does not submit itself to a registry. Generated build glue will
/// eventually retain and enumerate these values explicitly.
#[derive(Debug, Clone, Copy)]
pub struct StaticArtifactRegistration {
    /// Digest of the complete persistent artifact key.
    pub artifact: ArtifactKeyDigest,
    /// Statically retained entries described by the artifact manifest.
    pub entries: &'static [StaticEntryDescriptor],
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::parse_beam;

    use super::*;
    use crate::{
        AbiKind, AbiLayout, AbiRequirement, ArtifactAbiRequirements, ArtifactCallConvention,
        ArtifactDefinition, ArtifactDefinitionLinkage, ArtifactDimensions, ArtifactObjectIdentity,
        ArtifactSchemaVersions, CodeCtx, CodegenPolicy, CompilerIdentity, CpuProfile, Fingerprint,
        HELPER_CATALOG_VERSION, NativeFrame, NativeFunctionIdentity, NativeFunctionRole,
        NativeHelper, PersistentArtifactKey, RuntimeIdentity, TargetSpec,
    };

    extern "C" fn inert_entry(_frame: *mut NativeFrame, _code: *const CodeCtx) -> u64 {
        0
    }

    static ENTRIES: &[StaticEntryDescriptor] = &[StaticEntryDescriptor {
        entry: inert_entry,
        ordinal: ArtifactEntryOrdinal::new(7),
    }];
    static REGISTRATION: StaticArtifactRegistration = StaticArtifactRegistration {
        artifact: ArtifactKeyDigest::new([0x55; 32]),
        entries: ENTRIES,
    };

    #[test]
    fn descriptors_are_passive_values() {
        assert_eq!(REGISTRATION.artifact.as_bytes(), &[0x55; 32]);
        assert_eq!(REGISTRATION.entries.len(), 1);
        assert_eq!(REGISTRATION.entries[0].ordinal.get(), 7);
        assert_eq!(core::mem::size_of::<ArtifactEntryOrdinal>(), 4);
        assert_eq!(core::mem::offset_of!(StaticEntryDescriptor, entry), 0);
    }

    fn manifest() -> ArtifactManifest {
        let source = parse_beam(dreamvm_test_fixtures::fixture_bytes("factorial"))
            .expect("committed factorial fixture parses")
            .source_identity;
        let key = PersistentArtifactKey::try_new(
            source,
            ArtifactDimensions {
                schemas: ArtifactSchemaVersions {
                    native_abi: crate::NATIVE_ABI_VERSION,
                    manifest: crate::ARTIFACT_MANIFEST_ENCODING_VERSION,
                    lowering: 2,
                    helper: 3,
                    dispatch: 4,
                    admission: 5,
                    deopt: 6,
                    continuation: 7,
                    cost: 8,
                },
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
                    otp_release: "29.0.1".to_owned(),
                    runtime_profile: "full".to_owned(),
                    runtime_archives: BTreeMap::new(),
                    features: BTreeSet::new(),
                    capabilities: BTreeSet::new(),
                    helper_abi: Fingerprint::new([0x11; 32]),
                    bif_abi: Fingerprint::new([0x22; 32]),
                },
            },
        )
        .expect("raw fixture has a persistent key");
        let version = crate::NATIVE_ABI_VERSION;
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
                    Vec::new(),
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
