//! Memory-accounting tests for compact publication and holder authority.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingTableId, BuildRequest, CanonicalDefinitionClosure, Compact16CodeBindingTable,
    CompactTableLimits, CompactTokenError, Heap8CodeBindingTable, ModuleGeneration, ModuleId,
    NativeTextMemory, ShareableTextIdentity, TextArtifactRef, TextArtifactStore, TextBacking,
    TextStoreId, TextStoreLimits, VmDomainId, VmLifecycle, Wide24CodeBindingTable,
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
                backend: "compact-authority-accounting".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-authority-accounting".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xa1; 32]),
                bif_abi: Fingerprint::new([0xa2; 32]),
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

fn store(id: u64, entries: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries: entries,
            max_bytes: 4_096,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 8,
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

fn limits() -> CompactTableLimits {
    CompactTableLimits {
        max_segments: 2,
        slots_per_segment: 4,
        max_free_slots: 8,
        max_routes: 4,
    }
}

fn module(value: u64) -> ModuleId {
    ModuleId::new(nonzero(value))
}

fn generation(value: u64) -> ModuleGeneration {
    ModuleGeneration::new(nonzero(value))
}

fn publish<P: dreamvm_jit_cranelift::CompactTokenPolicy>(
    table: &dreamvm_jit_cranelift::CompactCodeBindingTable<P>,
    text: TextArtifactRef,
    module: ModuleId,
    generation_value: u64,
) -> dreamvm_jit_cranelift::CompactBindingRef<P> {
    let token = table
        .prepare_publication(module, generation(generation_value))
        .expect("publication prepares");
    table
        .publish_current(token, text)
        .expect("publication commits")
}

macro_rules! assert_memory_conserves {
    ($table:expr) => {{
        let state = $table.snapshot();
        let memory = $table
            .memory_snapshot()
            .expect("memory snapshot is checked");
        assert!(state.state_ledger_conserves());
        assert!(state.holder_ledger_conserves());
        assert!(memory.conserves());
        memory
    }};
}

#[test]
fn candidates_charge_shared_capacity_once_and_release_live_authority() {
    let store = store(301, 1);
    let text = published_text(&store, 1);

    macro_rules! exercise {
        ($table:expr, $module:expr, $heap_cell:expr) => {{
            let initial = assert_memory_conserves!($table);
            assert_eq!(initial.shared.slot_initialized_bytes, 0);
            assert_eq!(initial.shared.slot_capacity_bytes, 0);
            assert_eq!(initial.retained_authority.current_accounted_bytes, 0);

            let binding = publish(&$table, text.clone(), module($module), 1);
            let published = assert_memory_conserves!($table);
            assert!(published.shared.slot_initialized_bytes > 0);
            assert!(
                published.shared.slot_capacity_bytes >= published.shared.slot_initialized_bytes
            );
            assert!(
                published.shared.current_accounted_bytes > initial.shared.current_accounted_bytes
            );
            assert_eq!(published.retained_authority.current_accounted_bytes, 0);

            let active = $table.enter(&binding).expect("active authority");
            let active_memory = assert_memory_conserves!($table);
            assert_eq!(
                active_memory.retained_authority.current_outer_bytes,
                active_memory.layout.active_outer_bytes
            );
            assert_eq!(
                active_memory
                    .retained_authority
                    .current_retained_table_arc_handle_bytes,
                0
            );

            let stopped = active.suspend().expect("authority suspends");
            let stopped_memory = assert_memory_conserves!($table);
            assert_eq!(
                stopped_memory.retained_authority.current_outer_bytes,
                stopped_memory.layout.suspended_outer_bytes
            );
            assert_eq!(
                stopped_memory
                    .retained_authority
                    .current_unique_heap_cell_payload_bytes,
                stopped_memory.layout.stopped_unique_heap_cell_payload_bytes
            );
            assert_eq!(
                stopped_memory
                    .retained_authority
                    .current_retained_table_arc_handle_bytes,
                stopped_memory.layout.retained_table_arc_handle_bytes
            );
            assert_eq!(
                stopped_memory.layout.stopped_unique_heap_cell_payload_bytes > 0,
                $heap_cell
            );
            assert_eq!(
                stopped_memory.retained_authority.current_accounted_bytes,
                stopped_memory.layout.suspended_outer_bytes
                    + stopped_memory.layout.stopped_unique_heap_cell_payload_bytes
            );

            stopped.materialize();
            let released = assert_memory_conserves!($table);
            assert_eq!(released.retained_authority.current_accounted_bytes, 0);
            assert!(
                released.retained_authority.peak_accounted_bytes
                    >= stopped_memory.retained_authority.current_accounted_bytes
            );
            assert_eq!(
                released.shared.current_accounted_bytes,
                published.shared.current_accounted_bytes
            );

            $table
                .unload_current(&binding)
                .expect("published binding unloads");
            let unloaded = assert_memory_conserves!($table);
            assert_eq!(unloaded.retained_authority.current_accounted_bytes, 0);
            assert_eq!(
                unloaded.shared.current_accounted_bytes,
                released.shared.current_accounted_bytes
            );
        }};
    }

    let heap8 = Heap8CodeBindingTable::new(table_id(301, 1), limits()).expect("Heap8 table");
    exercise!(heap8, 1, true);
    let compact =
        Compact16CodeBindingTable::new(table_id(301, 2), limits()).expect("Compact16 table");
    exercise!(compact, 2, false);
    let wide = Wide24CodeBindingTable::new(table_id(301, 3), limits()).expect("Wide24 table");
    exercise!(wide, 3, false);
}

#[test]
fn reload_purge_and_close_preserve_accounting_until_final_release() {
    let store = store(302, 1);
    let text = published_text(&store, 2);
    let table = Compact16CodeBindingTable::new(table_id(302, 1), limits()).expect("table");
    let old = publish(&table, text.clone(), module(1), 1);
    let stopped = table
        .enter(&old)
        .expect("old enters while current")
        .suspend()
        .expect("old suspends");
    let current = publish(&table, text, module(1), 2);

    table.hard_purge(&old).expect("old purge commits");
    let purging = assert_memory_conserves!(table);
    assert_eq!(
        purging.retained_authority.current_outer_bytes,
        purging.layout.suspended_outer_bytes
    );
    assert_eq!(table.snapshot().logically_resident_bindings, 2);

    stopped.materialize();
    let old_released = assert_memory_conserves!(table);
    assert_eq!(old_released.retained_authority.current_accounted_bytes, 0);
    assert_eq!(table.snapshot().logically_resident_bindings, 1);

    let exit = table
        .enter(&current)
        .expect("current enters")
        .into_exit()
        .expect("current transfers to exit");
    table.begin_close();
    let closing = assert_memory_conserves!(table);
    assert_eq!(table.snapshot().lifecycle, VmLifecycle::Closing);
    assert_eq!(
        closing.retained_authority.current_outer_bytes,
        closing.layout.exit_outer_bytes
    );
    exit.consume();

    let closed = assert_memory_conserves!(table);
    assert_eq!(table.snapshot().lifecycle, VmLifecycle::Closed);
    assert_eq!(closed.retained_authority.current_accounted_bytes, 0);
    assert!(closed.peak_accounted_bytes >= closing.current_accounted_bytes);
    assert_eq!(store.snapshot().live_binding_leases, 0);
}

#[test]
fn opaque_holders_charge_outer_authority_without_duplicate_arc_bytes() {
    let store = store(303, 1);
    let table = Heap8CodeBindingTable::new(table_id(303, 1), limits()).expect("table");
    let binding = publish(&table, published_text(&store, 3), module(1), 1);
    let active = table.enter(&binding).expect("active authority");
    let statepoint = active.acquire_statepoint().expect("statepoint authority");
    let two_holders = assert_memory_conserves!(table);
    assert_eq!(
        two_holders.retained_authority.current_outer_bytes,
        two_holders.layout.active_outer_bytes + two_holders.layout.statepoint_outer_bytes
    );
    assert_eq!(
        two_holders
            .retained_authority
            .current_retained_table_arc_handle_bytes,
        two_holders.layout.retained_table_arc_handle_bytes
    );
    drop(active);
    let statepoint_only = assert_memory_conserves!(table);
    assert_eq!(
        statepoint_only.retained_authority.current_accounted_bytes,
        statepoint_only.layout.statepoint_outer_bytes
    );
    statepoint.release();

    let active = table.enter(&binding).expect("active authority");
    let exact = active
        .acquire_exact_generation_reference()
        .expect("exact authority");
    drop(active);
    let exact_only = assert_memory_conserves!(table);
    assert_eq!(
        exact_only.retained_authority.current_accounted_bytes,
        exact_only.layout.exact_generation_outer_bytes
    );
    assert_eq!(
        exact_only
            .retained_authority
            .current_retained_table_arc_handle_bytes,
        exact_only.layout.retained_table_arc_handle_bytes
    );
    exact.release();
    assert_eq!(
        assert_memory_conserves!(table)
            .retained_authority
            .current_accounted_bytes,
        0
    );
}

#[test]
fn foreign_heap8_authority_releases_only_its_source_vm_account() {
    let store = store(304, 1);
    let public_id = table_id(304, 1);
    let source = Heap8CodeBindingTable::new(public_id, limits()).expect("source table");
    let target = Heap8CodeBindingTable::new(public_id, limits()).expect("target table");
    let binding = publish(&source, published_text(&store, 4), module(1), 1);
    let stopped = source
        .enter(&binding)
        .expect("source enters")
        .suspend()
        .expect("source suspends");
    let source_live = assert_memory_conserves!(source);
    let target_initial = assert_memory_conserves!(target);

    assert!(matches!(
        target.enter(&binding),
        Err(CompactTokenError::ForeignBinding)
    ));
    match stopped.resume(&target) {
        Err(CompactTokenError::ForeignToken) => {}
        Err(error) => panic!("unexpected foreign result: {error}"),
        Ok(active) => {
            drop(active);
            panic!("foreign authority authenticated")
        }
    }

    let source_released = assert_memory_conserves!(source);
    let target_after = assert_memory_conserves!(target);
    assert_eq!(
        source_released.retained_authority.current_accounted_bytes,
        0
    );
    assert!(
        source_released.retained_authority.peak_accounted_bytes
            >= source_live.retained_authority.current_accounted_bytes
    );
    assert_eq!(
        target_after.current_accounted_bytes,
        target_initial.current_accounted_bytes
    );
    assert_eq!(
        target_after.peak_accounted_bytes,
        target_initial.peak_accounted_bytes
    );

    source.begin_close();
    assert_eq!(source.snapshot().lifecycle, VmLifecycle::Closed);
    assert_memory_conserves!(source);
    assert_eq!(target.snapshot().lifecycle, VmLifecycle::Open);
    assert_memory_conserves!(target);
}

#[test]
fn tombstones_and_exhaustion_do_not_invent_or_release_capacity() {
    let store = store(305, 1);
    let text = published_text(&store, 5);
    let one_slot = CompactTableLimits {
        max_segments: 1,
        slots_per_segment: 1,
        max_free_slots: 1,
        max_routes: 2,
    };
    let table = Heap8CodeBindingTable::with_generation_seed(
        table_id(305, 1),
        one_slot,
        u64::from(u32::MAX),
    )
    .expect("terminal slot generation is representable");
    let terminal = publish(&table, text.clone(), module(1), 1);
    let allocated = assert_memory_conserves!(table);
    table
        .unload_current(&terminal)
        .expect("terminal slot tombstones");
    let tombstoned = assert_memory_conserves!(table);
    assert_eq!(table.snapshot().tombstoned_slots, 1);
    assert_eq!(
        tombstoned.shared.current_accounted_bytes,
        allocated.shared.current_accounted_bytes
    );
    assert_eq!(
        tombstoned.shared.slot_capacity_bytes,
        allocated.shared.slot_capacity_bytes
    );

    let blocked = table
        .prepare_publication(module(2), generation(1))
        .expect("second route prepares");
    assert!(matches!(
        table.publish_current(blocked, text.clone()),
        Err(CompactTokenError::SlotCapacity)
    ));
    let capacity_rejected = assert_memory_conserves!(table);
    assert_eq!(capacity_rejected.shared, tombstoned.shared);

    let route_exhausted =
        Heap8CodeBindingTable::with_generation_seeds(table_id(305, 2), limits(), 1, u64::MAX)
            .expect("terminal route seed is representable");
    let before = assert_memory_conserves!(route_exhausted);
    assert!(matches!(
        route_exhausted.prepare_publication(module(3), generation(1)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    let after = assert_memory_conserves!(route_exhausted);
    assert_eq!(after, before);

    let generation_exhausted =
        Heap8CodeBindingTable::new(table_id(305, 3), limits()).expect("table");
    let token = generation_exhausted
        .prepare_publication(module(4), generation(1))
        .expect("publication prepares");
    generation_exhausted.fault_next_publication_generation_exhausted();
    let before = generation_exhausted
        .memory_snapshot()
        .expect("memory snapshot is checked");
    assert!(before.conserves());
    assert!(matches!(
        generation_exhausted.publish_current(token, text),
        Err(CompactTokenError::GenerationExhausted)
    ));
    let after = assert_memory_conserves!(generation_exhausted);
    assert_eq!(
        after.current_accounted_bytes,
        before.current_accounted_bytes
    );
    assert_eq!(after.peak_accounted_bytes, before.peak_accounted_bytes);
}
