mod codec;
mod identity;

pub use identity::*;

#[cfg(test)]
pub(crate) use codec::*;

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use dreamvm_loader::{BeamSourceIdentity, RawBeamSha256};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::{
        ArtifactDimensions, ArtifactKeyDigest, ArtifactMaterialKind, ArtifactSchemaVersions,
        CodegenPolicy, CompilerIdentity, CpuProfile, Fingerprint, NativeExecutionProduct,
        NativeFunctionIdentity, NativeFunctionRole, NativeHelper, PersistentArtifactError,
        PersistentArtifactKey, RuntimeIdentity, TargetSpec, helper_abi_fingerprint,
    };

    #[test]
    fn portable_module_material_tags_decode() {
        assert_eq!(
            super::decode_material_kind(5),
            Ok(ArtifactMaterialKind::ModuleValueCoordinate)
        );
        assert_eq!(
            super::decode_material_kind(6),
            Ok(ArtifactMaterialKind::ModuleSelectCases)
        );
    }

    fn diagnostic_dimensions(live: bool) -> ArtifactDimensions {
        let mut codegen = CodegenPolicy::initial_static_object();
        if live {
            codegen.optimization_level = "none".to_owned();
            codegen.relocation_model = "jit-non-pic".to_owned();
            codegen.preserve_frame_pointers = true;
            codegen.unwind = true;
            codegen.per_function_sections = false;
            codegen.use_colocated_libcalls = false;
        }
        let mut target = TargetSpec::baseline_x86_64_linux();
        if live {
            target.cpu_profile = CpuProfile::HostDetected {
                detector: "cranelift-native".to_owned(),
            };
            target
                .isa_flags
                .insert("has_sse2".to_owned(), "true".to_owned());
        }
        ArtifactDimensions {
            product: NativeExecutionProduct::LegacyOwningAbi12,
            schemas: ArtifactSchemaVersions::new(1, 3, 1, 2, 4, 2, 3, 1),
            compiler: CompilerIdentity {
                backend: "cranelift".to_owned(),
                version: "0.133.1".to_owned(),
                shared_flags: BTreeMap::from([
                    (
                        "is_pic".to_owned(),
                        if live { "false" } else { "true" }.to_owned(),
                    ),
                    (
                        "opt_level".to_owned(),
                        if live { "none" } else { "speed" }.to_owned(),
                    ),
                ]),
            },
            target,
            codegen,
            runtime: RuntimeIdentity {
                otp_release: "29.0".to_owned(),
                runtime_profile: "release".to_owned(),
                runtime_archives: BTreeMap::from([(
                    "dreamvm-runtime".to_owned(),
                    Fingerprint::new([0x91; 32]),
                )]),
                features: BTreeSet::from(["unsafe-jit".to_owned()]),
                capabilities: BTreeSet::from(["native-aot-v1".to_owned()]),
                helper_abi: helper_abi_fingerprint(),
                bif_abi: Fingerprint::new([0x92; 32]),
            },
        }
    }

    fn diagnostic_artifact_key(raw: RawBeamSha256) -> NativeDiagnosticArtifactKey {
        let persistent = PersistentArtifactKey::try_new(
            BeamSourceIdentity::RawBeam(raw),
            diagnostic_dimensions(false),
        )
        .unwrap();
        NativeDiagnosticArtifactKey::new(&persistent)
    }

    fn diagnostic_producer(raw: RawBeamSha256, live: bool) -> NativeDiagnosticProducerIdentity {
        let mut dimensions = diagnostic_dimensions(live);
        dimensions
            .compiler
            .shared_flags
            .insert("effective_enable_verifier".to_owned(), "true".to_owned());
        NativeDiagnosticProducerIdentity::new(raw, dimensions).unwrap()
    }

    #[test]
    fn every_encodable_function_role_decodes() {
        for code in 0..=u8::MAX {
            if let Some(role) = NativeFunctionRole::from_code(code) {
                assert_eq!(role.code(), code);
                assert_eq!(decode_role(code), Ok(role));
            } else {
                assert!(decode_role(code).is_err());
            }
        }
    }

    #[test]
    fn producer_identity_rejects_selected_product_dimensions_with_a_typed_error() {
        let mut dimensions = diagnostic_dimensions(false);
        dimensions.product = NativeExecutionProduct::ExecutionWordIntegerMachineChildAbi21;
        assert_eq!(
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap_err(),
            PersistentArtifactError::RequiredProductFingerprints
        );
    }

    #[test]
    fn matched_raw_definition_has_one_shared_identity_across_products() {
        let raw = RawBeamSha256::new([0x11; 32]);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::FusedEntry);
        let navigation = vec![NativeDiagnosticMfa::new("probe", "run", 2, 7)];
        let jit = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(raw),
            function,
            navigation.clone(),
        );
        let aot = NativeDiagnosticDefinition::static_artifact(
            raw,
            ArtifactKeyDigest::new([0x22; 32]),
            function,
            navigation,
        );

        assert_eq!(jit.shared(), aot.shared());
        assert_eq!(jit.product(), NativeDiagnosticProduct::LiveJit);
        assert!(matches!(
            aot.product(),
            NativeDiagnosticProduct::StaticArtifact(_)
        ));
    }

    #[test]
    fn source_ids_resolve_beam_and_synthetic_origins_through_a_table() {
        let beam_id = NativeSourceId::from_index(0).unwrap();
        let synthetic_id = NativeSourceId::from_index(1).unwrap();
        let sites = [
            NativeSourceSite::new(
                beam_id,
                NativeSourceLocation::BeamInstruction { offset: 42 },
            ),
            NativeSourceSite::new(
                synthetic_id,
                NativeSourceLocation::Synthetic {
                    kind: SyntheticSourceKind::Deopt,
                    nearest_beam_offset: Some(42),
                },
            ),
        ];

        assert_eq!(
            NativeSourceId::from_cranelift_bits(beam_id.cranelift_bits()),
            Some(beam_id)
        );
        assert_eq!(sites[beam_id.index()].id(), beam_id);
        assert_eq!(
            sites[synthetic_id.index()].origin(),
            NativeSourceLocation::Synthetic {
                kind: SyntheticSourceKind::Deopt,
                nearest_beam_offset: Some(42),
            }
        );
        assert_eq!(NativeSourceId::from_index(u32::MAX as usize), None);
        assert_eq!(NativeSourceId::from_cranelift_bits(u32::MAX), None);
    }

    fn definition_record(product: NativeDiagnosticProduct) -> NativeDiagnosticRecord {
        let raw = RawBeamSha256::new([0x11; 32]);
        let artifact_key = diagnostic_artifact_key(raw);
        let function = NativeFunctionIdentity::new(7, NativeFunctionRole::Entry);
        let navigation = vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)];
        let (definition, catalog_entry, placement) = match product {
            NativeDiagnosticProduct::LiveJit => (
                NativeDiagnosticDefinition::live_jit(
                    BeamSourceIdentity::RawBeam(raw),
                    function,
                    navigation,
                ),
                None,
                NativeCodePlacement::LiveAddress(0x1234_5000),
            ),
            NativeDiagnosticProduct::StaticArtifact(_) => (
                NativeDiagnosticDefinition::static_artifact(
                    raw,
                    artifact_key.digest(),
                    function,
                    navigation,
                ),
                Some(3),
                NativeCodePlacement::ObjectSection {
                    section: ".text.dream_probe_run".to_owned(),
                    offset: 64,
                },
            ),
        };
        let beam = NativeSourceId::from_index(0).unwrap();
        let guard = NativeSourceId::from_index(1).unwrap();
        NativeDiagnosticRecord::Definition(NativeDefinitionDiagnostic {
            definition,
            producer: diagnostic_producer(raw, matches!(product, NativeDiagnosticProduct::LiveJit)),
            comparison_artifact: Some(artifact_key),
            backend: NativeDiagnosticBackend::Cranelift,
            recipe: NativeEmissionRecipe::Ordinary { entry_label: 7 },
            symbol: "dream_probe_run_1".to_owned(),
            catalog_entry,
            sources: vec![
                NativeSourceSite::new(beam, NativeSourceLocation::BeamInstruction { offset: 41 }),
                NativeSourceSite::new(
                    guard,
                    NativeSourceLocation::Synthetic {
                        kind: SyntheticSourceKind::Guard,
                        nearest_beam_offset: Some(41),
                    },
                ),
            ],
            decisions: vec![
                NativeSemanticDecision::TypeFactAvailable {
                    fact_id: NativeTypeFactId::from_index(0).unwrap(),
                    source: beam,
                    value: NativeDiagnosticValue::X(0),
                    fact: NativeTypeFact::SmallInteger,
                },
                NativeSemanticDecision::TypeFactConsumed {
                    fact_id: NativeTypeFactId::from_index(0).unwrap(),
                    source: guard,
                },
                NativeSemanticDecision::Guard {
                    source: guard,
                    kind: NativeGuardKind::SmallInteger,
                    disposition: NativeGuardDisposition::Elided,
                },
                NativeSemanticDecision::HelperCall {
                    source: beam,
                    helper: NativeHelper::StoreInt,
                },
                NativeSemanticDecision::Exit {
                    source: beam,
                    kind: NativeExitKind::Return,
                },
            ],
            evidence: Box::new(NativeCompilerEvidence {
                raw_clif: NativeDiagnosticText::new("function u0:0() system_v { return }"),
                canonical_clif: NativeDiagnosticText::new(
                    "function definition() system_v { return }",
                ),
                vcode: Some(NativeDiagnosticText::new("block0:\n  ret")),
                machine_code: NativeDiagnosticBytes::new(vec![
                    0x55, 0x48, 0x89, 0xe5, 0xe8, 0, 0, 0, 0, 0x5d, 0xc3,
                ]),
                placement,
                source_ranges: vec![
                    NativeMachineSourceRange {
                        start: 0,
                        end: 4,
                        source: guard,
                    },
                    NativeMachineSourceRange {
                        start: 4,
                        end: 11,
                        source: beam,
                    },
                ],
                frame_to_fp_offset: 16,
                alignment: 16,
                relocations: vec![NativeDiagnosticRelocation {
                    offset: 4,
                    width: 4,
                    kind: NativeDiagnosticRelocationKind::Call,
                    backend_kind: "X86CallPCRel4".to_owned(),
                    target: NativeDiagnosticRelocationTarget::Helper(NativeHelper::StoreInt),
                    addend: -4,
                }],
            }),
        })
    }

    fn rejection_record() -> NativeDiagnosticRecord {
        let raw_beam = RawBeamSha256::new([0x33; 32]);
        NativeDiagnosticRecord::Rejection(NativeRejectionDiagnostic {
            raw_beam,
            producer: diagnostic_producer(raw_beam, true),
            comparison_artifact: Some(diagnostic_artifact_key(raw_beam)),
            backend: NativeDiagnosticBackend::Cranelift,
            product: NativeDiagnosticProduct::LiveJit,
            entry_label: 9,
            navigation: vec![NativeDiagnosticMfa::new("probe", "receive", 0, 9)],
            phase: NativeRejectionPhase::Admission,
            reason: NativeRejectionReason::UnsupportedOpcode,
            detail: "unsupported opcode: wait".to_owned(),
            source: Some(NativeSourceLocation::BeamInstruction { offset: 88 }),
        })
    }

    #[test]
    fn definition_records_round_trip_deterministically_for_jit_and_aot() {
        for record in [
            definition_record(NativeDiagnosticProduct::LiveJit),
            definition_record(NativeDiagnosticProduct::StaticArtifact(
                ArtifactKeyDigest::new([0x44; 32]),
            )),
        ] {
            let first = record.canonical_bytes().unwrap();
            let second = record.canonical_bytes().unwrap();
            assert_eq!(first, second);
            let decoded = NativeDiagnosticRecord::decode(&first).unwrap();
            let NativeDiagnosticRecord::Definition(definition) = &decoded else {
                unreachable!()
            };
            assert_eq!(
                definition.producer.dimensions().compiler.shared_flags["opt_level"],
                match definition.definition.product() {
                    NativeDiagnosticProduct::LiveJit => "none",
                    NativeDiagnosticProduct::StaticArtifact(_) => "speed",
                }
            );
            let comparison = definition.comparison_artifact.as_ref().unwrap();
            assert_eq!(comparison.raw_beam(), definition.producer.raw_beam());
            assert_eq!(
                definition.producer.fingerprint(),
                Fingerprint::new(Sha256::digest(definition.producer.canonical_contract()).into())
            );
            assert_ne!(
                definition.producer.canonical_contract(),
                comparison.canonical_bytes()
            );
            assert_eq!(
                definition.evidence.relocations[0].backend_kind,
                "X86CallPCRel4"
            );
            assert_eq!(decoded, record);
        }
    }

    #[test]
    fn rejection_record_round_trips() {
        let record = rejection_record();
        let bytes = record.canonical_bytes().unwrap();

        assert_eq!(NativeDiagnosticRecord::decode(&bytes), Ok(record));
    }

    #[test]
    fn codec_rejects_header_damage_unknown_records_and_trailing_bytes() {
        let bytes = rejection_record().canonical_bytes().unwrap();

        let mut bad_magic = bytes.clone();
        bad_magic[0] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bad_magic),
            Err(NativeDiagnosticError::InvalidMagic)
        );

        let mut bad_version = bytes.clone();
        bad_version[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert_eq!(
            NativeDiagnosticRecord::decode(&bad_version),
            Err(NativeDiagnosticError::UnsupportedEncodingVersion(2))
        );

        let mut nonzero_reserved = bytes.clone();
        nonzero_reserved[16] = 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&nonzero_reserved),
            Err(NativeDiagnosticError::NonzeroReserved)
        );

        let mut unknown_record = bytes.clone();
        unknown_record[20] = 99;
        assert_eq!(
            NativeDiagnosticRecord::decode(&unknown_record),
            Err(NativeDiagnosticError::UnknownTag {
                field: "record",
                tag: 99,
            })
        );

        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(
            NativeDiagnosticRecord::decode(&trailing),
            Err(NativeDiagnosticError::TrailingBytes)
        );
    }

    #[test]
    fn codec_rejects_corrupted_evidence_and_invalid_utf8() {
        let mut bytes = definition_record(NativeDiagnosticProduct::LiveJit)
            .canonical_bytes()
            .unwrap();
        let machine = [0x55, 0x48, 0x89, 0xe5, 0xe8, 0, 0, 0, 0, 0x5d, 0xc3];
        let machine_at = bytes
            .windows(machine.len())
            .position(|window| window == machine)
            .unwrap();
        bytes[machine_at] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::DigestMismatch {
                field: "machine code",
            })
        );

        let mut bytes = rejection_record().canonical_bytes().unwrap();
        let module_at = bytes
            .windows(b"probe".len())
            .position(|window| window == b"probe")
            .unwrap();
        bytes[module_at] = 0xff;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::InvalidUtf8)
        );
    }

    #[test]
    fn codec_rejects_damaged_artifact_provenance_and_relocation_spelling() {
        let mut bytes = definition_record(NativeDiagnosticProduct::LiveJit)
            .canonical_bytes()
            .unwrap();
        let key_magic = bytes
            .windows(b"DREAMAOT".len())
            .rposition(|window| window == b"DREAMAOT")
            .unwrap();
        bytes[key_magic] ^= 1;
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::InvalidArtifactKey)
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.evidence.relocations[0].backend_kind.clear();
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "relocation backend kind",
            })
        );
    }

    fn unchecked_definition_bytes(record: &NativeDefinitionDiagnostic) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NATIVE_DIAGNOSTIC_MAGIC);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_ENCODING_VERSION);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
        put_u32(&mut bytes, 0);
        put_u8(&mut bytes, 1);
        put_u24_reserved(&mut bytes);
        encode_definition(&mut bytes, record);
        bytes
    }

    fn unchecked_rejection_bytes(record: &NativeRejectionDiagnostic) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(NATIVE_DIAGNOSTIC_MAGIC);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_ENCODING_VERSION);
        put_u32(&mut bytes, NATIVE_DIAGNOSTIC_SCHEMA_VERSION);
        put_u32(&mut bytes, 0);
        put_u8(&mut bytes, 2);
        put_u24_reserved(&mut bytes);
        encode_rejection(&mut bytes, record);
        bytes
    }

    #[test]
    fn codec_rejects_nondense_sources_and_noncanonical_recipe_members() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.sources[0] = NativeSourceSite::new(
            NativeSourceId::from_index(1).unwrap(),
            NativeSourceLocation::BeamInstruction { offset: 41 },
        );
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "source table IDs",
            })
        );

        record.sources[0] = NativeSourceSite::new(
            NativeSourceId::from_index(0).unwrap(),
            NativeSourceLocation::BeamInstruction { offset: 41 },
        );
        record.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::RawBeam(RawBeamSha256::new([0x11; 32])),
            NativeFunctionIdentity::new(7, NativeFunctionRole::FusedCall),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        record.recipe = NativeEmissionRecipe::FusedCall {
            members: vec![7, 6],
            selected_entry: 7,
        };
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "recipe members",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.evidence.source_ranges[1].start = 3;
        let bytes = unchecked_definition_bytes(&record);
        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "machine source ranges",
            })
        );
    }

    #[test]
    fn codec_rejects_noncanonical_navigation_order() {
        let NativeDiagnosticRecord::Rejection(mut record) = rejection_record() else {
            unreachable!()
        };
        record
            .navigation
            .push(NativeDiagnosticMfa::new("probe", "earlier", 0, 8));
        let bytes = unchecked_rejection_bytes(&record);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "MFA navigation order",
            })
        );
    }

    #[test]
    fn codec_rejects_dangling_type_fact_references() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.decisions[1] = NativeSemanticDecision::TypeFactConsumed {
            fact_id: NativeTypeFactId::from_index(1).unwrap(),
            source: NativeSourceId::from_index(1).unwrap(),
        };
        let bytes = unchecked_definition_bytes(&record);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::Noncanonical {
                field: "consumed type fact reference",
            })
        );
    }

    #[test]
    fn codec_rejects_synthetic_persistence_and_product_mismatch() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.definition = NativeDiagnosticDefinition::live_jit(
            BeamSourceIdentity::Synthetic,
            NativeFunctionIdentity::new(7, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "definition raw BEAM identity",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.producer = diagnostic_producer(RawBeamSha256::new([0x12; 32]), true);
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer raw BEAM source",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        record.comparison_artifact = Some(diagnostic_artifact_key(RawBeamSha256::new([0x12; 32])));
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "comparison raw BEAM source",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.compiler.backend = "other-backend".to_owned();
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer backend",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) = definition_record(
            NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new([0x55; 32])),
        ) else {
            unreachable!()
        };
        record.definition = NativeDiagnosticDefinition::static_artifact(
            RawBeamSha256::new([0x11; 32]),
            ArtifactKeyDigest::new([0x66; 32]),
            NativeFunctionIdentity::new(7, NativeFunctionRole::Entry),
            vec![NativeDiagnosticMfa::new("probe", "run", 1, 7)],
        );
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "static comparison digest",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) = definition_record(
            NativeDiagnosticProduct::StaticArtifact(ArtifactKeyDigest::new([0x55; 32])),
        ) else {
            unreachable!()
        };
        record.comparison_artifact = None;
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "static comparison artifact",
            })
        );
    }

    #[test]
    fn codec_rejects_unnamed_producer_provenance() {
        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.compiler.version.clear();
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer compiler identity",
            })
        );

        let NativeDiagnosticRecord::Definition(mut record) =
            definition_record(NativeDiagnosticProduct::LiveJit)
        else {
            unreachable!()
        };
        let mut dimensions = diagnostic_dimensions(true);
        dimensions.target.cpu_profile = CpuProfile::HostDetected {
            detector: String::new(),
        };
        record.producer =
            NativeDiagnosticProducerIdentity::new(RawBeamSha256::new([0x11; 32]), dimensions)
                .unwrap();
        assert_eq!(
            NativeDiagnosticRecord::Definition(record).canonical_bytes(),
            Err(NativeDiagnosticError::Noncanonical {
                field: "producer host detector",
            })
        );
    }

    #[test]
    fn codec_applies_bounds_before_declared_collection_allocation() {
        let mut bytes = rejection_record().canonical_bytes().unwrap();
        let module_offset = bytes
            .windows(b"probe".len())
            .position(|window| window == b"probe")
            .unwrap();
        let navigation_count_offset = module_offset - 16;
        bytes[navigation_count_offset..navigation_count_offset + 8]
            .copy_from_slice(&u64::MAX.to_le_bytes());
        bytes.truncate(navigation_count_offset + 8);

        assert_eq!(
            NativeDiagnosticRecord::decode(&bytes),
            Err(NativeDiagnosticError::LimitExceeded {
                field: "navigation",
                maximum: NativeDiagnosticDecodeLimits::default().max_navigation_entries,
            })
        );
    }
}
