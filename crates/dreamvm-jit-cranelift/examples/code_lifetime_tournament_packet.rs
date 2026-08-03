//! Print one deterministic RA-7 code-lifetime shadow packet.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingExitKind, BindingMemory, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    CodeBindingTable, ModuleGeneration, ModuleId, NativeTextMemory, ShareableTextIdentity,
    TextArtifactStore, TextBacking, TextStoreId, TextStoreLimits, VmDomainId,
    capture_code_lifetime_tournament,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("fixture identity is nonzero")
}

fn identity() -> ShareableTextIdentity {
    let artifact = PersistentArtifactKey::try_new(
        BeamSourceIdentity::RawBeam(RawBeamSha256::new([0x71; 32])),
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: NATIVE_ABI_VERSION,
                manifest: 1,
                lowering: 1,
                helper: 1,
                dispatch: 1,
                admission: 1,
                deopt: 1,
                continuation: 1,
                cost: 1,
            },
            compiler: CompilerIdentity {
                backend: "cranelift-shadow".to_owned(),
                version: "protocol-v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "code-lifetime-tournament".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0x72; 32]),
                bif_abi: Fingerprint::new([0x73; 32]),
            },
        },
    )
    .expect("raw fixture source admits persistent identity");
    let definition = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let closure = CanonicalDefinitionClosure::try_new(
        definition,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        Vec::new(),
    )
    .expect("fixture definition is closed");
    ShareableTextIdentity::try_new(artifact, vec![closure]).expect("fixture identity is shareable")
}

fn main() {
    let store = TextArtifactStore::new(
        TextStoreId::new(nonzero(1)),
        TextStoreLimits {
            max_entries: 4,
            max_bytes: 64 * 1024,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 8,
        },
        4,
    )
    .expect("example store has valid fixed capacities");
    let identity = identity();
    let permit = match store.request_build(identity.clone(), 4_096) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("first request must own the build"),
    };
    let join = match store.request_build(identity, 4_096) {
        BuildRequest::Join(join) => join,
        _ => panic!("same-key request must join"),
    };
    let text = permit
        .publish(NativeTextMemory {
            backing: TextBacking::JitArenaShadow,
            text_bytes: 1_024,
            descriptor_bytes: 256,
            source_map_bytes: 512,
            relocation_bytes: 128,
        })
        .expect("shadow text publishes");
    assert!(matches!(
        join.resolution(),
        dreamvm_jit_cranelift::BuildResolution::Published(_)
    ));

    let table = CodeBindingTable::new(BindingTableId::new(VmDomainId::new(nonzero(1)), nonzero(1)));
    let module = ModuleId::new(nonzero(1));
    let token = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(1)))
        .expect("VM accepts publication preparation");
    let binding = table
        .publish_current(
            token,
            text,
            BindingMemory {
                semantic_material_bytes: 320,
                owner_extent_bytes: 192,
            },
        )
        .expect("initial binding publishes")
        .current;
    let active = table
        .enter_external(module)
        .expect("current entry resolves");
    active.inherited_local_call();
    let suspended = active.suspend().expect("active lease transfers");
    let active = suspended.resume().expect("suspended lease resumes");
    active
        .into_exit_record(BindingExitKind::Deopt)
        .expect("active lease transfers to exit record")
        .consume();

    let packet = capture_code_lifetime_tournament(&store, &table);
    println!(
        "protocol={} scope={} selected={} conserves={} text_entries={} text_bytes={} metadata_bytes={} live_outcomes={} current_bindings={} active={} suspended={} exit_records={} stopped_lease_bytes={} stopped_100k_bytes={} raw_handle_payload_bytes={} jit_compiler_owners={} jit_virtual_reserve_bytes={} blockers={} unavailable={}",
        packet.protocol,
        packet.scope,
        packet.selected_for_production,
        packet.conserves(),
        packet.text.published_entries,
        packet.text.published_jit_bytes,
        packet.text.accounted_metadata_bytes,
        packet.text.live_outcome_slots,
        packet.bindings.current_bindings,
        packet.bindings.quiescence.active,
        packet.bindings.quiescence.suspended,
        packet.bindings.quiescence.exit_records,
        packet.binding_memory.stopped_process_suspended_lease_bytes,
        packet.stopped_token_density[1].shadow_owner_bytes,
        packet
            .binding_memory
            .current_copy_native_handle_payload_bytes,
        packet.text.current_jit_compiler_owners,
        packet.text.current_jit_virtual_reserve_bytes,
        packet.production_blockers.len(),
        packet.unavailable.len(),
    );
    assert_eq!(
        table.binding_state(&binding),
        Some(dreamvm_jit_cranelift::BindingState::Current)
    );
}
