//! Focused RA-7 text and binding lifetime protocol tests.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    AdmissionFailure, BindingAdmissionGate, BindingExitKind, BindingMemory,
    BindingPublicationError, BindingState, BindingTableId, BuildFinishError, BuildRejectReason,
    BuildRequest, BuildResolution, CanonicalDefinitionClosure, CodeBindingTable,
    DirectTextDependency, ModuleGeneration, ModuleId, NativeTextMemory, ShareableTextIdentity,
    ShareableTextIdentityError, SoftPurgeOutcome, TextArtifactRef, TextArtifactStore, TextBacking,
    TextStoreConfigError, TextStoreId, TextStoreLifecycle, TextStoreLimits, VmDomainId,
    VmLifecycle, capture_code_lifetime_tournament,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("test identity is nonzero")
}

fn artifact(seed: u8, producer: &str) -> PersistentArtifactKey {
    PersistentArtifactKey::try_new(
        BeamSourceIdentity::RawBeam(RawBeamSha256::new([seed; 32])),
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: NATIVE_ABI_VERSION,
                manifest: 1,
                lowering: 2,
                helper: 3,
                dispatch: 4,
                admission: 5,
                deopt: 6,
                continuation: 7,
                cost: 8,
            },
            compiler: CompilerIdentity {
                backend: producer.to_owned(),
                version: "test-v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "code-lifetime-test".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xa1; 32]),
                bif_abi: Fingerprint::new([0xa2; 32]),
            },
        },
    )
    .expect("raw source admits persistent artifact identity")
}

fn identity(seed: u8, producer: &str) -> ShareableTextIdentity {
    let definition = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let closure = CanonicalDefinitionClosure::try_new(
        definition,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        Vec::new(),
    )
    .expect("ordinary definition is canonical");
    ShareableTextIdentity::try_new(artifact(seed, producer), vec![closure])
        .expect("single definition is closed")
}

fn memory(backing: TextBacking, text_bytes: u64) -> NativeTextMemory {
    NativeTextMemory {
        backing,
        text_bytes,
        descriptor_bytes: 32,
        source_map_bytes: 16,
        relocation_bytes: 8,
    }
}

fn store(id: u64, entries: u64, bytes: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries: entries,
            max_bytes: bytes,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: entries.saturating_add(4),
        },
        4,
    )
    .expect("test store has valid fixed capacities")
}

fn publish_text(store: &TextArtifactStore, identity: ShareableTextIdentity) -> TextArtifactRef {
    let permit = match store.request_build(identity, 1_024) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("test text must receive build authority"),
    };
    permit
        .publish(memory(TextBacking::JitArenaShadow, 512))
        .expect("test text publishes")
}

fn table(vm: u64, instance: u64) -> CodeBindingTable {
    CodeBindingTable::new(BindingTableId::new(
        VmDomainId::new(nonzero(vm)),
        nonzero(instance),
    ))
}

fn publish_binding(
    table: &CodeBindingTable,
    text: TextArtifactRef,
    module: ModuleId,
    generation: u64,
) -> dreamvm_jit_cranelift::BindingId {
    let token = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(generation)))
        .expect("publication token");
    table
        .publish_current(
            token,
            text,
            BindingMemory {
                semantic_material_bytes: 80,
                owner_extent_bytes: 48,
            },
        )
        .expect("binding publishes")
        .current
}

#[test]
fn shareable_identity_requires_full_key_and_closed_vm_neutral_dependencies() {
    let entry = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let callee = NativeFunctionIdentity::new(4, NativeFunctionRole::Entry);
    let entry_closure = CanonicalDefinitionClosure::try_new(
        entry,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        vec![DirectTextDependency::LocalDefinition(callee)],
    )
    .expect("dependency order is canonical");
    assert_eq!(
        ShareableTextIdentity::try_new(artifact(1, "jit"), vec![entry_closure]),
        Err(ShareableTextIdentityError::OpenLocalDefinition {
            definition: entry,
            target: callee,
        })
    );
    let entry_closure = CanonicalDefinitionClosure::try_new(
        entry,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        vec![DirectTextDependency::LocalDefinition(callee)],
    )
    .expect("closed dependency is canonical");
    let callee_closure = CanonicalDefinitionClosure::try_new(
        callee,
        NativeEmissionRecipe::Ordinary { entry_label: 4 },
        Vec::new(),
    )
    .expect("callee definition is canonical");
    assert!(
        ShareableTextIdentity::try_new(artifact(1, "jit"), vec![entry_closure, callee_closure],)
            .is_ok()
    );

    assert!(matches!(
        CanonicalDefinitionClosure::try_new(
            entry,
            NativeEmissionRecipe::Ordinary { entry_label: 2 },
            vec![DirectTextDependency::VmLocalDirectTarget(
                "dispatch-slot-address".to_owned()
            )],
        ),
        Err(ShareableTextIdentityError::VmLocalDirectTarget { .. })
    ));
    assert!(matches!(
        CanonicalDefinitionClosure::try_new(
            entry,
            NativeEmissionRecipe::Ordinary { entry_label: 9 },
            Vec::new(),
        ),
        Err(ShareableTextIdentityError::NonCanonicalRecipe { .. })
    ));

    let tail_entry = NativeFunctionIdentity::new(6, NativeFunctionRole::TailEntry);
    let tail_body = NativeFunctionIdentity::new(8, NativeFunctionRole::TailBody);
    let wrong_tail_body = NativeFunctionIdentity::new(10, NativeFunctionRole::TailBody);
    assert_eq!(
        CanonicalDefinitionClosure::try_new(
            tail_entry,
            NativeEmissionRecipe::TailEntryWrapper { body: tail_body },
            Vec::new(),
        ),
        Err(ShareableTextIdentityError::MissingRecipeDependency {
            definition: tail_entry,
            target: tail_body,
        })
    );
    assert_eq!(
        CanonicalDefinitionClosure::try_new(
            tail_entry,
            NativeEmissionRecipe::TailEntryWrapper { body: tail_body },
            vec![DirectTextDependency::LocalDefinition(wrong_tail_body)],
        ),
        Err(ShareableTextIdentityError::MissingRecipeDependency {
            definition: tail_entry,
            target: tail_body,
        })
    );

    let fused_entry = NativeFunctionIdentity::new(12, NativeFunctionRole::FusedEntry);
    let fused_body = NativeFunctionIdentity::new(14, NativeFunctionRole::FusedBody);
    assert_eq!(
        CanonicalDefinitionClosure::try_new(
            fused_entry,
            NativeEmissionRecipe::FusedEntryWrapper {
                entry_label: 12,
                body: fused_body,
            },
            Vec::new(),
        ),
        Err(ShareableTextIdentityError::MissingRecipeDependency {
            definition: fused_entry,
            target: fused_body,
        })
    );
    let wrong_fused_body = NativeFunctionIdentity::new(16, NativeFunctionRole::FusedBody);
    assert_eq!(
        CanonicalDefinitionClosure::try_new(
            fused_entry,
            NativeEmissionRecipe::FusedEntryWrapper {
                entry_label: 12,
                body: fused_body,
            },
            vec![DirectTextDependency::LocalDefinition(wrong_fused_body)],
        ),
        Err(ShareableTextIdentityError::MissingRecipeDependency {
            definition: fused_entry,
            target: fused_body,
        })
    );

    let jit = identity(3, "cranelift-jit");
    let aot = identity(3, "cranelift-object");
    assert_ne!(jit, aot, "producer dimensions remain part of the full key");
    let store = store(1, 2, 4_096);
    let _jit = publish_text(&store, jit);
    let aot = match store.request_build(aot, 1_024) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("distinct linked producer receives independent admission"),
    };
    let _linked = aot
        .publish(memory(TextBacking::LinkedExecutable, 384))
        .expect("linked executable publication uses the shared protocol");
    let snapshot = store.snapshot();
    assert_eq!(snapshot.published_entries, 2);
    assert_eq!(snapshot.published_jit_bytes, 568);
    assert_eq!(snapshot.published_linked_bytes, 440);
    assert!(capture_code_lifetime_tournament(&store, &table(7, 7)).conserves());
}

#[test]
fn metadata_and_terminal_outcome_caps_are_admission_authorities() {
    let probe = TextArtifactStore::new(
        TextStoreId::new(nonzero(20)),
        TextStoreLimits {
            max_entries: 2,
            max_bytes: 4_096,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 1,
        },
        1,
    )
    .expect("probe store has valid fixed capacities");
    let base_metadata = probe.snapshot().store_base_metadata_bytes;
    drop(probe);
    assert!(matches!(
        TextArtifactStore::new(
            TextStoreId::new(nonzero(23)),
            TextStoreLimits {
                max_entries: 2,
                max_bytes: 4_096,
                max_metadata_bytes: base_metadata - 1,
                max_outcomes: 1,
            },
            1,
        ),
        Err(TextStoreConfigError::MetadataCapTooSmall { .. })
    ));

    let metadata_capped = TextArtifactStore::new(
        TextStoreId::new(nonzero(21)),
        TextStoreLimits {
            max_entries: 2,
            max_bytes: 4_096,
            max_metadata_bytes: base_metadata,
            max_outcomes: 1,
        },
        1,
    )
    .expect("base metadata exactly fits its cap");
    assert!(matches!(
        metadata_capped.request_build(identity(20, "jit"), 128),
        BuildRequest::Bypass(AdmissionFailure::MetadataCap)
    ));
    assert!(capture_code_lifetime_tournament(&metadata_capped, &table(20, 1)).conserves());

    let outcome_capped = TextArtifactStore::new(
        TextStoreId::new(nonzero(22)),
        TextStoreLimits {
            max_entries: 2,
            max_bytes: 4_096,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 1,
        },
        1,
    )
    .expect("outcome-cap fixture has valid fixed capacities");
    let first_identity = identity(21, "jit");
    let permit = match outcome_capped.request_build(first_identity.clone(), 128) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("first build owns the sole outcome slot"),
    };
    let join = match outcome_capped.request_build(first_identity.clone(), 128) {
        BuildRequest::Join(join) => join,
        _ => panic!("same-key request joins"),
    };
    drop(permit);
    assert_eq!(
        join.resolution(),
        BuildResolution::Rejected(BuildRejectReason::Cancelled)
    );
    assert!(matches!(
        outcome_capped.request_build(first_identity.clone(), 128),
        BuildRequest::Bypass(AdmissionFailure::OutcomeCap)
    ));
    drop(join);
    let retry = match outcome_capped.request_build(first_identity, 128) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("dropping the terminal join releases the outcome slot"),
    };
    retry
        .publish(memory(TextBacking::JitArenaShadow, 64))
        .expect("retry publishes after bounded terminal outcome release");
    assert!(capture_code_lifetime_tournament(&outcome_capped, &table(21, 1)).conserves());
}

#[test]
fn build_singleflight_cancellation_caps_and_close_conserve_exactly() {
    let store = store(2, 1, 1_024);
    let first = identity(1, "jit");
    let permit = match store.request_build(first.clone(), 1_024) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("first request must build"),
    };
    let join = match store.request_build(first.clone(), 1_024) {
        BuildRequest::Join(join) => join,
        _ => panic!("same key must join even at cap"),
    };
    assert_eq!(join.resolution(), BuildResolution::Pending);
    assert!(matches!(
        store.request_build(identity(2, "jit"), 1),
        BuildRequest::Bypass(AdmissionFailure::EntryCap)
    ));
    drop(permit);
    assert_eq!(
        join.resolution(),
        BuildResolution::Rejected(BuildRejectReason::Cancelled)
    );

    let retry = match store.request_build(first.clone(), 1_024) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("cancelled build leaves no negative cache"),
    };
    retry
        .reject_backend()
        .expect("backend reject resolves once");
    assert!(matches!(
        store.request_build(identity(2, "jit"), 1_025),
        BuildRequest::Bypass(AdmissionFailure::ByteCap)
    ));

    let closing_permit = match store.request_build(first.clone(), 1_024) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("retry after backend rejection is admitted"),
    };
    let closing_join = match store.request_build(first, 1_024) {
        BuildRequest::Join(join) => join,
        _ => panic!("closing joiner exists"),
    };
    store.close();
    assert_eq!(
        closing_join.resolution(),
        BuildResolution::Rejected(BuildRejectReason::StoreClosed)
    );
    assert_eq!(
        closing_permit.publish(memory(TextBacking::JitArenaShadow, 128)),
        Err(BuildFinishError::AlreadyResolved)
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.lifecycle, TextStoreLifecycle::Closed);
    assert_eq!(snapshot.building_entries, 0);
    assert_eq!(snapshot.counters.builder_cancellations, 1);
    assert_eq!(snapshot.counters.backend_rejections, 1);
    assert_eq!(snapshot.counters.close_cancellations, 1);
    assert!(capture_code_lifetime_tournament(&store, &table(9, 9)).conserves());
}

#[test]
fn validation_and_oversized_output_release_reservations_for_retry() {
    let store = store(3, 1, 256);
    let id = identity(3, "jit");
    let empty = match store.request_build(id.clone(), 128) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("empty-text case is admitted"),
    };
    assert_eq!(
        empty.publish(memory(TextBacking::JitArenaShadow, 0)),
        Err(BuildFinishError::EmptyText)
    );
    let oversized = match store.request_build(id.clone(), 128) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("validation rejection releases reservation"),
    };
    assert_eq!(
        oversized.publish(memory(TextBacking::JitArenaShadow, 128)),
        Err(BuildFinishError::Oversized {
            declared: 128,
            actual: 184,
        })
    );
    let final_build = match store.request_build(id, 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("oversized rejection releases reservation"),
    };
    final_build
        .publish(memory(TextBacking::JitArenaShadow, 128))
        .expect("bounded retry publishes");
    let packet = capture_code_lifetime_tournament(&store, &table(8, 8));
    assert_eq!(packet.text.counters.validation_rejections, 1);
    assert_eq!(packet.text.counters.oversized_rejections, 1);
    assert!(packet.conserves());
}

#[test]
fn same_public_table_identity_cannot_authenticate_foreign_tokens_or_bindings() {
    let store = store(31, 1, 4_096);
    let text = publish_text(&store, identity(31, "jit"));
    let public_id = BindingTableId::new(VmDomainId::new(nonzero(31)), nonzero(7));
    let first = CodeBindingTable::with_generation_seed(public_id, 1);
    let second = CodeBindingTable::with_generation_seed(public_id, 1);
    let module = ModuleId::new(nonzero(31));

    let foreign_token = first
        .prepare_publication(module, ModuleGeneration::new(nonzero(1)))
        .expect("first table mints a token");
    assert_eq!(foreign_token.table(), public_id);
    assert_eq!(foreign_token.route_generation(), 1);
    assert_eq!(
        second.publish_current(foreign_token, text.clone(), BindingMemory::default()),
        Err(BindingPublicationError::ForeignPublicationToken)
    );

    let first_binding = publish_binding(&first, text.clone(), module, 1);
    let second_binding = publish_binding(&second, text, module, 1);
    assert_eq!(first_binding.table(), public_id);
    assert_eq!(second_binding.table(), public_id);
    assert_eq!(first_binding.binding_generation(), nonzero(1));
    assert_eq!(second_binding.binding_generation(), nonzero(1));
    assert_ne!(first_binding, second_binding);
    assert!(matches!(
        second.acquire_exact_generation_reference(&first_binding),
        Err(BindingPublicationError::ForeignBindingId)
    ));
    assert!(matches!(
        first.acquire_exact_generation_reference(&second_binding),
        Err(BindingPublicationError::ForeignBindingId)
    ));
}

#[test]
fn soft_purge_abort_restores_old_entry_and_commit_retains_the_slot_until_retirement() {
    let store = store(32, 1, 4_096);
    let text = publish_text(&store, identity(32, "jit"));
    let table = table(32, 1);
    let module = ModuleId::new(nonzero(32));
    let old = publish_binding(&table, text.clone(), module, 1);
    let _current = publish_binding(&table, text.clone(), module, 2);
    let holder = table
        .enter_exact(module, ModuleGeneration::new(nonzero(1)))
        .expect("old code is enterable before soft purge");

    let checking = table
        .begin_soft_purge(module, ModuleGeneration::new(nonzero(1)))
        .expect("soft purge starts");
    assert_eq!(checking, old);
    assert_eq!(
        table.binding_state(&old),
        Some(BindingState::SoftPurgeChecking)
    );
    assert!(matches!(
        table.enter_exact(module, ModuleGeneration::new(nonzero(1))),
        Err(BindingPublicationError::EntryBlocked(
            BindingAdmissionGate::PurgeBlocked
        ))
    ));
    let checking_third = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("checking keeps a stable route snapshot");
    let survives_abort = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("soft abort must preserve this exact route snapshot");
    assert_eq!(
        table.publish_current(checking_third, text.clone(), BindingMemory::default()),
        Err(BindingPublicationError::OldGenerationOccupied)
    );
    assert_eq!(
        table.finish_soft_purge(&old).expect("soft purge checks"),
        SoftPurgeOutcome::Aborted
    );
    assert_eq!(table.binding_state(&old), Some(BindingState::Old));
    assert_eq!(
        table.publish_current(survives_abort, text.clone(), BindingMemory::default()),
        Err(BindingPublicationError::OldGenerationOccupied)
    );
    drop(holder);
    drop(
        table
            .enter_exact(module, ModuleGeneration::new(nonzero(1)))
            .expect("soft abort restores exact-old entry"),
    );

    let stale_after_retirement = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("token snapshots the occupied old slot");
    table
        .begin_soft_purge(module, ModuleGeneration::new(nonzero(1)))
        .expect("second soft purge starts");
    assert_eq!(
        table
            .finish_soft_purge(&old)
            .expect("quiescent check commits"),
        SoftPurgeOutcome::Committed
    );
    assert_eq!(table.binding_state(&old), Some(BindingState::Purging));
    let committed_third = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("committed purge still owns the old slot");
    assert_eq!(
        table.publish_current(committed_third, text.clone(), BindingMemory::default()),
        Err(BindingPublicationError::OldGenerationOccupied)
    );
    assert!(
        table
            .retire_if_quiescent(&old)
            .expect("committed purge retires once quiescent")
    );
    assert_eq!(
        table.publish_current(
            stale_after_retirement,
            text.clone(),
            BindingMemory::default()
        ),
        Err(BindingPublicationError::StalePublicationToken)
    );
    let third = publish_binding(&table, text, module, 3);
    assert_eq!(table.binding_state(&third), Some(BindingState::Current));
    table.reclaim(&old).expect("retired old code reclaims");

    let counters = table.snapshot().counters;
    assert_eq!(counters.soft_purge_checks, 2);
    assert_eq!(counters.soft_purge_aborts, 1);
    assert_eq!(counters.soft_purge_commits, 1);
}

#[test]
fn reload_routes_current_calls_and_move_only_leases_prove_purge_quiescence() {
    let store = store(4, 1, 4_096);
    let text = publish_text(&store, identity(4, "jit"));
    let table = table(1, 1);
    let module = ModuleId::new(nonzero(11));
    let first = publish_binding(&table, text.clone(), module, 1);
    let old_active = table
        .enter_external(module)
        .expect("first generation current");
    let second = publish_binding(&table, text.clone(), module, 2);
    assert_eq!(table.binding_state(&first), Some(BindingState::Old));
    assert_eq!(table.binding_state(&second), Some(BindingState::Current));

    let current_external = table
        .enter_external(module)
        .expect("external selects current");
    assert_eq!(current_external.binding(), second);
    drop(current_external);
    let current_dynamic = table
        .enter_dynamic(module)
        .expect("dynamic selects current");
    assert_eq!(current_dynamic.binding(), second);
    drop(current_dynamic);
    let exact_old = table
        .enter_exact(module, ModuleGeneration::new(nonzero(1)))
        .expect("exact old local entry remains eligible before purge");
    assert_eq!(exact_old.binding(), first);
    drop(exact_old);

    old_active.inherited_local_call();
    let statepoint = old_active
        .acquire_statepoint()
        .expect("active frame lends statepoint proof");
    let exact_reference = table
        .acquire_exact_generation_reference(&first)
        .expect("exact old-generation reference is explicit");
    let blocked_third = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("hard purge contender snapshots the occupied old slot");
    let purging = table
        .begin_hard_purge(module, ModuleGeneration::new(nonzero(1)))
        .expect("old binding enters purge");
    assert_eq!(purging, first);
    assert_eq!(
        table.publish_current(blocked_third, text.clone(), BindingMemory::default()),
        Err(BindingPublicationError::OldGenerationOccupied)
    );
    assert!(matches!(
        table.enter_exact(module, ModuleGeneration::new(nonzero(1))),
        Err(BindingPublicationError::EntryBlocked(
            BindingAdmissionGate::PurgeBlocked
        ))
    ));
    let suspended = old_active.suspend().expect("active lease transfers");
    assert!(
        !table
            .retire_if_quiescent(&first)
            .expect("purging state is legal")
    );
    statepoint.release();
    exact_reference.release();
    let active = suspended.resume().expect("suspended exact binding resumes");
    let exit = active
        .into_exit_record(BindingExitKind::Deopt)
        .expect("typed exit retains the binding");
    assert_eq!(exit.kind(), BindingExitKind::Deopt);
    assert!(
        !table
            .retire_if_quiescent(&first)
            .expect("exit record blocks retirement")
    );
    exit.consume();
    assert!(
        table
            .retire_if_quiescent(&first)
            .expect("all move-only proofs are gone")
    );
    table.reclaim(&first).expect("retired old binding reclaims");
    assert_eq!(table.binding_state(&first), None);

    table.set_observability_blocked(true);
    assert!(matches!(
        table.enter_external(module),
        Err(BindingPublicationError::EntryBlocked(
            BindingAdmissionGate::ObservabilityBlocked
        ))
    ));
    table.set_observability_blocked(false);
    drop(table.enter_external(module).expect("entry gate reopens"));
    let packet = capture_code_lifetime_tournament(&store, &table);
    assert!(!packet.selected_for_production);
    assert_eq!(packet.bindings.counters.exact_old_entries, 1);
    assert_eq!(packet.bindings.counters.inherited_local_calls, 1);
    assert_eq!(packet.bindings.counters.quiescence_blocked_checks, 2);
    assert!(packet.conserves());
}

#[test]
fn late_compile_cannot_publish_over_a_newer_vm_generation() {
    let store = store(5, 1, 4_096);
    let text = publish_text(&store, identity(5, "jit"));
    let table = table(2, 1);
    let module = ModuleId::new(nonzero(12));
    let _first = publish_binding(&table, text.clone(), module, 1);
    let winning = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(2)))
        .expect("winning token");
    let late = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(3)))
        .expect("late compile snapshots the old route generation");
    let winner = table
        .publish_current(winning, text.clone(), BindingMemory::default())
        .expect("newer VM generation publishes")
        .current;
    assert_eq!(
        table.publish_current(late, text, BindingMemory::default()),
        Err(BindingPublicationError::StalePublicationToken)
    );
    assert_eq!(
        table
            .enter_external(module)
            .expect("current route remains the winner")
            .binding(),
        winner
    );
    let counters = table.snapshot().counters;
    assert_eq!(counters.stale_publication_rejections, 1);
    assert_eq!(counters.late_artifacts_retained, 1);
}

#[test]
fn two_vms_share_only_text_and_shutdown_isolation_preserves_the_other_vm() {
    let store = store(6, 1, 4_096);
    let text = publish_text(&store, identity(6, "jit"));
    let module = ModuleId::new(nonzero(13));
    let first_vm = table(3, 1);
    let second_vm = table(4, 1);
    let first = publish_binding(&first_vm, text.clone(), module, 1);
    let second = publish_binding(&second_vm, text, module, 1);
    assert_ne!(first.table(), second.table());
    assert_eq!(store.snapshot().live_binding_leases, 2);

    first_vm.close_vm().expect("first VM begins close");
    assert_eq!(first_vm.binding_state(&first), Some(BindingState::Purging));
    assert!(
        first_vm
            .retire_if_quiescent(&first)
            .expect("first VM has no active lease")
    );
    first_vm.reclaim(&first).expect("first VM binding reclaims");
    assert_eq!(first_vm.snapshot().lifecycle, VmLifecycle::Closed);
    assert_eq!(store.snapshot().live_binding_leases, 1);
    let second_active = second_vm
        .enter_external(module)
        .expect("second VM route is independent");
    assert_eq!(second_active.binding(), second);
    drop(second_active);

    store.close();
    assert_eq!(store.snapshot().lifecycle, TextStoreLifecycle::Closing);
    second_vm.close_vm().expect("second VM begins close");
    assert!(
        second_vm
            .retire_if_quiescent(&second)
            .expect("second binding drains")
    );
    second_vm.reclaim(&second).expect("second binding reclaims");
    assert_eq!(store.snapshot().lifecycle, TextStoreLifecycle::Closed);
    assert!(capture_code_lifetime_tournament(&store, &second_vm).conserves());
}

#[test]
fn terminal_generation_exhaustion_refuses_wrap_without_publication() {
    let exhausted_store = TextArtifactStore::with_generation_seed(
        TextStoreId::new(nonzero(7)),
        TextStoreLimits {
            max_entries: 1,
            max_bytes: 1_024,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 2,
        },
        1,
        u64::MAX,
    )
    .expect("exhaustion fixture has valid fixed capacities");
    assert!(matches!(
        exhausted_store.request_build(identity(7, "jit"), 128),
        BuildRequest::Bypass(AdmissionFailure::GenerationExhausted)
    ));
    assert_eq!(
        exhausted_store.snapshot().counters.generation_exhaustions,
        1
    );

    let store = store(8, 1, 4_096);
    let text = publish_text(&store, identity(8, "jit"));
    let table = CodeBindingTable::with_generation_seed(
        BindingTableId::new(VmDomainId::new(nonzero(8)), nonzero(1)),
        u64::MAX,
    );
    let module = ModuleId::new(nonzero(14));
    let token = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(1)))
        .expect("token does not allocate a binding generation");
    assert_eq!(
        table.publish_current(token, text, BindingMemory::default()),
        Err(BindingPublicationError::GenerationExhausted)
    );
    assert_eq!(table.snapshot().current_bindings, 0);
}

#[test]
fn packet_attributes_model_memory_and_names_selection_blockers() {
    let store = store(9, 2, 8_192);
    let text = publish_text(&store, identity(9, "jit"));
    let table = table(9, 1);
    let module = ModuleId::new(nonzero(15));
    let _binding = publish_binding(&table, text, module, 1);
    for kind in [
        BindingExitKind::Yield,
        BindingExitKind::Error,
        BindingExitKind::ProcessExit,
    ] {
        let exit = table
            .enter_external(module)
            .expect("current entry")
            .into_exit_record(kind)
            .expect("typed exit transfer");
        assert_eq!(exit.kind(), kind);
        exit.consume();
    }
    let packet = capture_code_lifetime_tournament(&store, &table);
    assert_eq!(packet.text.current_jit_compiler_owners, 4);
    assert_eq!(
        packet.text.current_jit_virtual_reserve_bytes,
        4 * dreamvm_jit_cranelift::CURRENT_JIT_COMPILER_ARENA_VIRTUAL_RESERVE_BYTES
    );
    assert!(packet.binding_memory.stopped_process_suspended_lease_bytes > 0);
    assert_eq!(
        packet.binding_memory.stopped_process_suspended_lease_bytes,
        packet
            .binding_memory
            .stopped_table_arc_pointer_bytes
            .checked_add(packet.binding_memory.stopped_binding_id_bytes)
            .and_then(|bytes| {
                bytes.checked_add(packet.binding_memory.stopped_activation_kind_bytes)
            })
            .and_then(|bytes| {
                bytes.checked_add(packet.binding_memory.stopped_exit_kind_owner_bytes)
            })
            .and_then(|bytes| {
                bytes.checked_add(packet.binding_memory.stopped_active_text_lease_owner_bytes)
            })
            .and_then(|bytes| {
                bytes.checked_add(packet.binding_memory.stopped_layout_padding_bytes)
            })
            .expect("stopped-owner decomposition fits")
    );
    assert_eq!(packet.stopped_token_density[0].suspended_processes, 10_000);
    assert_eq!(
        packet.stopped_token_density[0].shadow_owner_bytes,
        10_000 * packet.binding_memory.stopped_process_suspended_lease_bytes
    );
    assert_eq!(packet.binding_memory.production_process_added_bytes, 0);
    assert_eq!(packet.bindings.counters.yield_exit_records, 1);
    assert_eq!(packet.bindings.counters.error_exit_records, 1);
    assert_eq!(packet.bindings.counters.process_exit_records, 1);
    assert_eq!(
        packet
            .binding_memory
            .current_copy_native_handle_payload_bytes,
        (2 * std::mem::size_of::<usize>()) as u64
    );
    assert!(
        packet
            .production_blockers
            .contains(&dreamvm_jit_cranelift::CodeLifetimeProductionBlocker::CopyRawNativeCodeHandleHasImplicitContextLifetime)
    );
    assert!(packet.production_blockers.contains(
        &dreamvm_jit_cranelift::CodeLifetimeProductionBlocker::CompactStoppedTokenRepresentationAndDensity
    ));
    assert!(packet.production_blockers.contains(
        &dreamvm_jit_cranelift::CodeLifetimeProductionBlocker::ShadowMutexArcProtocolIsNotSelectedProductionDesign
    ));
    assert!(packet.conserves());
}

#[cfg(all(
    target_arch = "x86_64",
    target_os = "linux",
    target_pointer_width = "64"
))]
#[test]
fn x86_64_linux_stopped_owner_layout_and_density_match_the_durable_packet() {
    let store = store(33, 1, 4_096);
    let table = table(33, 1);
    let packet = capture_code_lifetime_tournament(&store, &table);
    let memory = &packet.binding_memory;

    assert_eq!(memory.table_provenance_payload_bytes, 16);
    assert_eq!(memory.stopped_process_suspended_lease_bytes, 72);
    assert_eq!(memory.stopped_table_arc_pointer_bytes, 8);
    assert_eq!(memory.stopped_binding_id_bytes, 32);
    assert_eq!(memory.stopped_activation_kind_bytes, 1);
    assert_eq!(memory.stopped_exit_kind_owner_bytes, 1);
    assert_eq!(memory.stopped_active_text_lease_owner_bytes, 24);
    assert_eq!(memory.stopped_layout_padding_bytes, 6);

    for (projection, expected_processes, expected_bytes) in [
        (&packet.stopped_token_density[0], 10_000_u64, 720_000_u64),
        (&packet.stopped_token_density[1], 100_000, 7_200_000),
        (&packet.stopped_token_density[2], 1_000_000, 72_000_000),
    ] {
        assert_eq!(projection.suspended_processes, expected_processes);
        assert_eq!(projection.shadow_owner_bytes, expected_bytes);
        assert_eq!(
            expected_processes
                .checked_mul(memory.stopped_process_suspended_lease_bytes)
                .expect("durable density projection fits"),
            expected_bytes
        );
    }
    assert!(packet.conserves());
}

#[test]
fn binding_memory_accounting_reports_saturation_instead_of_claiming_exactness() {
    let store = store(30, 1, 4_096);
    let text = publish_text(&store, identity(30, "jit"));
    let table = table(30, 1);
    let module = ModuleId::new(nonzero(30));
    for generation in [1, 2] {
        let token = table
            .prepare_publication(module, ModuleGeneration::new(nonzero(generation)))
            .expect("publication token");
        table
            .publish_current(
                token,
                text.clone(),
                BindingMemory {
                    semantic_material_bytes: u64::MAX,
                    owner_extent_bytes: u64::MAX,
                },
            )
            .expect("two generations may coexist");
    }
    let packet = capture_code_lifetime_tournament(&store, &table);
    assert!(packet.bindings.memory_accounting_saturated);
    assert!(!packet.conserves());
}
