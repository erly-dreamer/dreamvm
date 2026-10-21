mod codec;
mod model;
mod validate;

pub use model::*;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::BeamSourceIdentity;
    use dreamvm_loader::parse_beam;

    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{
        AbiKind, AbiLayout, AbiRequirement, ArtifactDimensions, ArtifactEntryOrdinal,
        ArtifactFunctionSymbol, ArtifactKeyDigest, ArtifactSchemaVersions, CodegenPolicy,
        CompilerIdentity, CpuProfile, Fingerprint, HELPER_CATALOG_VERSION, NativeFunctionIdentity,
        NativeFunctionRole, NativeHelper, PersistentArtifactKey, RuntimeIdentity, TargetSpec,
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

    fn prepared_effect_manifest(
        body_callouts: usize,
    ) -> Result<ArtifactManifest, ArtifactManifestError> {
        let mut dimensions = key().dimensions().clone();
        dimensions.product = crate::NativeExecutionProduct::PreparedBifEffectLoopAbi21;
        let plan = Fingerprint::new([0x41; 32]);
        let layout = Fingerprint::new([0x42; 32]);
        let prepared_key = PersistentArtifactKey::try_new_prepared_bif_effect_loop(
            fixture_source(),
            dimensions,
            plan,
            layout,
        )
        .expect("prepared-effect product key has closed commitments");

        let version = crate::NativeExecutionProduct::PreparedBifEffectLoopAbi21.abi_version();
        let prepared_abi = ArtifactAbiRequirements::new(
            AbiRequirement {
                kind: AbiKind::RUNTIME_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(48, 8),
            },
            AbiRequirement {
                kind: AbiKind::CODE_CTX,
                minimum_version: version,
                minimum_layout: AbiLayout::new(24, 4),
            },
            AbiRequirement {
                kind: AbiKind::NATIVE_FRAME,
                minimum_version: version,
                minimum_layout: AbiLayout::new(128, 8),
            },
            HELPER_CATALOG_VERSION,
            NativeHelper::COUNT as u32,
        );
        let entry = NativeFunctionIdentity::new(2, NativeFunctionRole::PreparedBifEffectLoopEntry);
        let body = NativeFunctionIdentity::new(2, NativeFunctionRole::PreparedBifEffectLoopBody);
        let callout = NativeFunctionIdentity::new(2, NativeFunctionRole::PreparedBifEffectCallout);
        let mut relocations = vec![ArtifactRelocation::new(
            entry,
            4,
            body,
            ArtifactRelocationKind::PltRelative,
            ArtifactRelocationEncoding::X86Branch,
            32,
            -4,
        )];
        for index in 0..body_callouts {
            relocations.push(ArtifactRelocation::new(
                body,
                8 + (u64::try_from(index).expect("small test index") * 8),
                callout,
                ArtifactRelocationKind::PltRelative,
                ArtifactRelocationEncoding::X86Branch,
                32,
                -4,
            ));
        }
        ArtifactManifest::try_new(
            prepared_key,
            ArtifactObjectIdentity::from_bytes(b"prepared-effect-object"),
            prepared_abi,
            vec![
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
                    32,
                    vec![callout],
                    Vec::new(),
                ),
                ArtifactDefinition::new(
                    callout,
                    ArtifactDefinitionLinkage::InternalBody,
                    ArtifactCallConvention::SystemV,
                    16,
                    Vec::new(),
                    Vec::new(),
                ),
            ],
            Vec::new(),
            relocations,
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
    fn prepared_effect_graph_requires_one_body_callout_edge() {
        assert!(prepared_effect_manifest(1).is_ok());
        assert!(matches!(
            prepared_effect_manifest(2),
            Err(ArtifactManifestError::PreparedEffectLoopProductGraph)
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

        for role_tag in 12..=20 {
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
