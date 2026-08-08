//! State-ledger tests for compact publication and route authority.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingState, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, Compact16PublicationToken, CompactRouteEpochState,
    CompactTableLimits, CompactTokenError, ModuleGeneration, ModuleId, NativeTextMemory,
    ShareableTextIdentity, TextArtifactRef, TextArtifactStore, TextBacking, TextStoreId,
    TextStoreLimits, VmDomainId, VmLifecycle,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("test identity is nonzero")
}

fn identity(seed: u8) -> ShareableTextIdentity {
    let artifact = PersistentArtifactKey::try_new(
        BeamSourceIdentity::RawBeam(RawBeamSha256::new([seed; 32])),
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
                backend: "compact-publication-test".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-publication".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xc1; 32]),
                bif_abi: Fingerprint::new([0xc2; 32]),
            },
        },
    )
    .expect("raw source identity");
    let definition = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let closure = CanonicalDefinitionClosure::try_new(
        definition,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        Vec::new(),
    )
    .expect("canonical definition");
    ShareableTextIdentity::try_new(artifact, vec![closure]).expect("closed identity")
}

fn store(id: u64, max_entries: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries,
            max_bytes: max_entries.saturating_mul(1_024),
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: max_entries.saturating_add(2),
        },
        1,
    )
    .expect("test store has valid capacities")
}

fn published_text(store: &TextArtifactStore, seed: u8) -> TextArtifactRef {
    let permit = match store.request_build(identity(seed), 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("test build admitted"),
    };
    permit
        .publish(NativeTextMemory {
            backing: TextBacking::JitArenaShadow,
            text_bytes: 128,
            descriptor_bytes: 8,
            source_map_bytes: 8,
            relocation_bytes: 8,
        })
        .expect("test text publishes")
}

fn table_id(vm: u64, allocation: u64) -> BindingTableId {
    BindingTableId::new(VmDomainId::new(nonzero(vm)), nonzero(allocation))
}

fn limits(slots: u32, routes: u32) -> CompactTableLimits {
    CompactTableLimits {
        max_segments: 1,
        slots_per_segment: slots,
        max_free_slots: slots,
        max_routes: routes,
    }
}

fn module(value: u32) -> ModuleId {
    ModuleId::new(nonzero(u64::from(value)))
}

fn generation(value: u64) -> ModuleGeneration {
    ModuleGeneration::new(nonzero(value))
}

fn publish(
    table: &Compact16CodeBindingTable,
    text: TextArtifactRef,
    module: ModuleId,
    generation_value: u64,
) -> dreamvm_jit_cranelift::Compact16BindingRef {
    let token = table
        .prepare_publication(module, generation(generation_value))
        .expect("publication prepares");
    table
        .publish_current(token, text)
        .expect("publication commits")
}

fn assert_send<T: Send>() {}

#[test]
fn publication_token_is_move_only_but_can_cross_a_compile_worker_boundary() {
    assert_send::<Compact16PublicationToken>();
}

#[test]
fn absent_route_headroom_rejects_terminal_seed_at_prepare_without_mutation() {
    let table =
        Compact16CodeBindingTable::with_generation_seeds(table_id(1, 1), limits(2, 1), 1, u64::MAX)
            .expect("table geometry is valid");

    assert!(matches!(
        table.prepare_publication(module(1), generation(1)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    let snapshot = table.snapshot();
    assert_eq!(snapshot.route_count, 0);
    assert_eq!(snapshot.logically_resident_bindings, 0);
    assert_eq!(snapshot.state_ledger.publication_token_prepare_attempts, 1);
    assert_eq!(
        snapshot.state_ledger.publication_token_prepare_rejections,
        1
    );
    assert_eq!(snapshot.state_ledger.prepare_route_headroom_rejections, 1);
    assert!(snapshot.publication_token_adjudication_complete);
    assert!(snapshot.state_ledger_conserves());
}

#[test]
fn absent_route_exact_boundary_publishes_then_mandatory_clear_tombstones_route() {
    let store = store(2, 1);
    let table = Compact16CodeBindingTable::with_generation_seeds(
        table_id(2, 1),
        limits(1, 1),
        1,
        u64::MAX - 1,
    )
    .expect("table geometry is valid");
    let binding = publish(&table, published_text(&store, 2), module(2), 1);

    assert_eq!(
        table.route_epoch_state(module(2)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
    );
    assert_eq!(store.snapshot().live_binding_leases, 1);
    table
        .unload_current(&binding)
        .expect("mandatory clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(2)),
        Some(CompactRouteEpochState::Tombstoned)
    );
    assert_eq!(store.snapshot().live_binding_leases, 0);
    let snapshot = table.snapshot();
    assert_eq!(snapshot.tombstoned_routes, 1);
    assert_eq!(snapshot.state_ledger.current_unloads, 1);
    assert_eq!(snapshot.state_ledger.logical_binding_reclaims, 1);
    assert!(snapshot.state_ledger_conserves());
}

#[test]
fn empty_route_exact_boundary_can_publish_and_consume_its_final_clear() {
    let store = store(3, 2);
    let table = Compact16CodeBindingTable::with_generation_seeds(
        table_id(3, 1),
        limits(1, 1),
        1,
        u64::MAX - 3,
    )
    .expect("table geometry is valid");
    let first = publish(&table, published_text(&store, 3), module(3), 1);
    table.unload_current(&first).expect("first clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(3)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 2)))
    );

    let second = publish(&table, published_text(&store, 4), module(3), 2);
    assert_eq!(
        table.route_epoch_state(module(3)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
    );
    table
        .unload_current(&second)
        .expect("terminal clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(3)),
        Some(CompactRouteEpochState::Tombstoned)
    );
    assert!(matches!(
        table.prepare_publication(module(3), generation(3)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    assert!(table.snapshot().state_ledger_conserves());
}

#[test]
fn replacement_exact_boundary_reserves_publication_and_both_future_clears() {
    let store = store(4, 2);
    let table = Compact16CodeBindingTable::with_generation_seeds(
        table_id(4, 1),
        limits(2, 1),
        1,
        u64::MAX - 3,
    )
    .expect("table geometry is valid");
    let old = publish(&table, published_text(&store, 5), module(4), 1);
    let current = publish(&table, published_text(&store, 6), module(4), 2);
    assert_eq!(table.binding_state(&old), Some(BindingState::Old));
    assert_eq!(
        table.route_epoch_state(module(4)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 2)))
    );

    table.hard_purge(&old).expect("old clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(4)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
    );
    table
        .unload_current(&current)
        .expect("current clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(4)),
        Some(CompactRouteEpochState::Tombstoned)
    );
    assert!(table.snapshot().state_ledger_conserves());
}

#[test]
fn replacement_without_both_clear_advances_fails_at_prepare_and_is_atomic() {
    let store = store(5, 1);
    let table = Compact16CodeBindingTable::with_generation_seeds(
        table_id(5, 1),
        limits(1, 1),
        1,
        u64::MAX - 2,
    )
    .expect("table geometry is valid");
    let current = publish(&table, published_text(&store, 7), module(5), 1);
    let before = table.snapshot();
    let leases_before_prepare = store.snapshot().live_binding_leases;

    assert!(matches!(
        table.prepare_publication(module(5), generation(2)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    let after = table.snapshot();
    assert_eq!(after.current_bindings, before.current_bindings);
    assert_eq!(after.route_count, before.route_count);
    assert_eq!(
        after.logically_resident_bindings,
        before.logically_resident_bindings
    );
    assert_eq!(
        table.route_epoch_state(module(5)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 2)))
    );
    assert_eq!(
        after.state_ledger.publications,
        before.state_ledger.publications
    );
    assert_eq!(store.snapshot().live_binding_leases, leases_before_prepare);
    assert_eq!(after.state_ledger.publication_token_prepare_attempts, 2);
    assert_eq!(after.state_ledger.publication_token_prepare_rejections, 1);
    assert_eq!(after.state_ledger.prepare_route_headroom_rejections, 1);
    assert!(after.state_ledger_conserves());

    table
        .unload_current(&current)
        .expect("reserved clear succeeds");
    assert_eq!(
        table.route_epoch_state(module(5)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
    );
    assert!(matches!(
        table.prepare_publication(module(5), generation(3)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    assert_eq!(
        table.route_epoch_state(module(5)),
        Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
    );
    assert_eq!(store.snapshot().live_binding_leases, 0);
    assert!(table.snapshot().state_ledger_conserves());
}

#[test]
fn failed_slot_publication_drops_acquired_binding_lease_without_route_mutation() {
    let store = store(6, 2);
    let table = Compact16CodeBindingTable::new(table_id(6, 1), limits(1, 2))
        .expect("table geometry is valid");
    let first = publish(&table, published_text(&store, 8), module(6), 1);
    let second_text = published_text(&store, 9);
    let second = table
        .prepare_publication(module(7), generation(1))
        .expect("second route prepares");
    assert_eq!(store.snapshot().live_binding_leases, 1);

    assert!(matches!(
        table.publish_current(second, second_text),
        Err(CompactTokenError::SlotCapacity)
    ));
    assert_eq!(store.snapshot().live_binding_leases, 1);
    let snapshot = table.snapshot();
    assert_eq!(snapshot.route_count, 1);
    assert_eq!(snapshot.current_bindings, 1);
    assert_eq!(snapshot.state_ledger.publications, 1);
    assert_eq!(snapshot.state_ledger.publication_rejections, 1);
    assert!(snapshot.state_ledger_conserves());

    table.unload_current(&first).expect("first binding clears");
    assert_eq!(store.snapshot().live_binding_leases, 0);
}

#[test]
fn delayed_absent_snapshot_never_revives_after_route_creation_and_clear() {
    let store = store(7, 2);
    let table = Compact16CodeBindingTable::new(table_id(7, 1), limits(1, 1))
        .expect("table geometry is valid");
    let delayed = table
        .prepare_publication(module(8), generation(1))
        .expect("absent snapshot prepares");
    let winner = publish(&table, published_text(&store, 10), module(8), 2);
    table.unload_current(&winner).expect("winner clears");

    assert!(matches!(
        table.publish_current(delayed, published_text(&store, 11)),
        Err(CompactTokenError::StalePublicationToken)
    ));
    let snapshot = table.snapshot();
    assert_eq!(snapshot.route_count, 1);
    assert_eq!(snapshot.logically_resident_bindings, 0);
    assert_eq!(snapshot.state_ledger.stale_publication_rejections, 1);
    assert!(snapshot.state_ledger_conserves());
}

#[test]
fn slot_generation_tombstone_prevents_reuse() {
    let store = store(8, 2);
    let table = Compact16CodeBindingTable::with_generation_seed(
        table_id(8, 1),
        limits(1, 2),
        u64::from(u32::MAX),
    )
    .expect("terminal slot generation is valid");
    let first = publish(&table, published_text(&store, 12), module(9), 1);
    table.unload_current(&first).expect("terminal slot clears");
    assert_eq!(table.snapshot().tombstoned_slots, 1);

    let second = table
        .prepare_publication(module(10), generation(1))
        .expect("route headroom is independent of slots");
    assert!(matches!(
        table.publish_current(second, published_text(&store, 13)),
        Err(CompactTokenError::SlotCapacity)
    ));
    let snapshot = table.snapshot();
    assert_eq!(snapshot.state_ledger.generation_tombstones, 1);
    assert!(snapshot.state_ledger_conserves());
}

#[test]
fn plain_drop_is_protocol_mutation_free_and_explicit_abandon_classifies() {
    let table = Compact16CodeBindingTable::new(table_id(9, 1), limits(1, 1))
        .expect("table geometry is valid");
    let implicit = table
        .prepare_publication(module(11), generation(1))
        .expect("token prepares");
    let after_prepare = table.snapshot();
    drop(implicit);
    assert_eq!(table.snapshot(), after_prepare);
    assert_eq!(
        after_prepare.publication_tokens_not_locally_classified,
        Some(1)
    );
    assert!(!after_prepare.publication_token_adjudication_complete);
    assert!(!after_prepare.state_ledger_conserves());

    let explicit_table = Compact16CodeBindingTable::new(table_id(9, 2), limits(1, 1))
        .expect("table geometry is valid");
    let explicit = explicit_table
        .prepare_publication(module(11), generation(1))
        .expect("token prepares");
    explicit_table
        .abandon_publication(explicit)
        .expect("owned token abandons");
    let snapshot = explicit_table.snapshot();
    assert_eq!(snapshot.publication_tokens_not_locally_classified, Some(0));
    assert!(snapshot.publication_token_adjudication_complete);
    assert!(snapshot.state_ledger_conserves());
}

#[test]
fn foreign_token_never_authenticates_and_source_adjudication_stays_incomplete() {
    let store = store(10, 1);
    let first = Compact16CodeBindingTable::new(table_id(10, 1), limits(1, 1))
        .expect("first table is valid");
    let second = Compact16CodeBindingTable::new(table_id(10, 1), limits(1, 1))
        .expect("second allocation may share public identity");
    let token = first
        .prepare_publication(module(12), generation(1))
        .expect("source token prepares");

    assert!(matches!(
        second.publish_current(token, published_text(&store, 14)),
        Err(CompactTokenError::ForeignPublicationToken)
    ));
    let source = first.snapshot();
    assert_eq!(source.publication_tokens_not_locally_classified, Some(1));
    assert!(!source.state_ledger_conserves());
    let target = second.snapshot();
    assert_eq!(target.state_ledger.foreign_publication_rejections, 1);
    assert!(target.state_ledger_conserves());
}

#[test]
fn close_logically_reclaims_entries_but_stale_handles_retain_table_arc() {
    let store = store(11, 1);
    let table = Compact16CodeBindingTable::new(table_id(11, 1), limits(1, 1))
        .expect("table geometry is valid");
    let binding = publish(&table, published_text(&store, 15), module(13), 1);
    let retained = binding.clone();
    table.begin_close();

    assert_eq!(table.binding_state(&binding), None);
    assert_eq!(store.snapshot().live_binding_leases, 0);
    let snapshot = table.snapshot();
    assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
    assert_eq!(snapshot.state_ledger.close_logical_reclaims, 1);
    assert_eq!(snapshot.logically_resident_bindings, 0);
    assert!(!snapshot.selected_for_production);
    assert!(snapshot.state_ledger_conserves());

    drop(table);
    assert_eq!(retained.table(), table_id(11, 1));
    assert_eq!(retained.slot(), binding.slot());
}

#[test]
fn close_classifies_an_in_progress_soft_purge_before_logical_reclaim() {
    let store = store(12, 2);
    let table = Compact16CodeBindingTable::new(table_id(12, 1), limits(2, 1))
        .expect("table geometry is valid");
    let old = publish(&table, published_text(&store, 16), module(14), 1);
    let _current = publish(&table, published_text(&store, 17), module(14), 2);
    table.begin_soft_purge(&old).expect("soft purge begins");

    table.begin_close();
    let snapshot = table.snapshot();
    assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
    assert_eq!(snapshot.state_ledger.soft_purge_checks, 1);
    assert_eq!(snapshot.state_ledger.soft_purge_close_supersessions, 1);
    assert_eq!(snapshot.state_ledger.close_logical_reclaims, 2);
    assert!(snapshot.state_ledger_conserves());
}
