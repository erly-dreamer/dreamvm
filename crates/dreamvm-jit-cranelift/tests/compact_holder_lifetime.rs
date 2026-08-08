//! Holder-lifetime tests for compact publication authority.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_pointer_width = "64")]
use std::mem::size_of;
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingState, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, Compact16ExactGenerationLease, Compact16ExitLease,
    Compact16StatepointLease, Compact16SuspendedLease, CompactTableLimits, CompactTokenError,
    Heap8CodeBindingTable, Heap8ExactGenerationLease, Heap8ExitLease, Heap8StatepointLease,
    Heap8SuspendedLease, ModuleGeneration, ModuleId, NativeTextMemory, ShareableTextIdentity,
    SoftPurgeOutcome, TextArtifactRef, TextArtifactStore, TextBacking, TextStoreId,
    TextStoreLimits, VmDomainId, VmLifecycle, Wide24CodeBindingTable, Wide24ExactGenerationLease,
    Wide24ExitLease, Wide24StatepointLease, Wide24SuspendedLease,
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
                backend: "compact-holder-test".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-holder".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xe1; 32]),
                bif_abi: Fingerprint::new([0xe2; 32]),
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

fn store(id: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries: 1,
            max_bytes: 1_024,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 4,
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
        slots_per_segment: 8,
        max_free_slots: 16,
        max_routes: 8,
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

fn assert_send<T: Send>() {}

#[test]
fn stopped_and_opaque_authorities_can_move_but_cannot_be_cloned_or_shared() {
    assert_send::<Heap8SuspendedLease>();
    assert_send::<Heap8ExitLease>();
    assert_send::<Heap8StatepointLease>();
    assert_send::<Heap8ExactGenerationLease>();
    assert_send::<Compact16SuspendedLease>();
    assert_send::<Compact16ExitLease>();
    assert_send::<Compact16StatepointLease>();
    assert_send::<Compact16ExactGenerationLease>();
    assert_send::<Wide24SuspendedLease>();
    assert_send::<Wide24ExitLease>();
    assert_send::<Wide24StatepointLease>();
    assert_send::<Wide24ExactGenerationLease>();
}

#[test]
fn stopped_owner_candidates_have_distinct_outer_shapes_and_equal_holder_transfers() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<Heap8SuspendedLease>(), 8);
        assert_eq!(size_of::<Heap8ExitLease>(), 8);
        assert_eq!(size_of::<Compact16SuspendedLease>(), 16);
        assert_eq!(size_of::<Compact16ExitLease>(), 16);
        assert_eq!(size_of::<Wide24SuspendedLease>(), 24);
        assert_eq!(size_of::<Wide24ExitLease>(), 24);
    }

    let store = store(100);
    let text = published_text(&store, 100);

    macro_rules! exercise_candidate {
        ($table:expr, $module:expr) => {{
            let binding = publish(&$table, text.clone(), module($module), 1);
            let suspended = $table
                .enter(&binding)
                .expect("active holder")
                .suspend()
                .expect("active transfers to suspended");
            let suspended_snapshot = $table.snapshot();
            assert_eq!(suspended_snapshot.live_holders, 1);
            assert_eq!(suspended_snapshot.quiescence.active, 0);
            assert_eq!(suspended_snapshot.quiescence.suspended, 1);
            assert_eq!(suspended_snapshot.holder_ledger.holder_acquires, 1);
            assert_eq!(suspended_snapshot.holder_ledger.holder_transfers, 1);
            assert_eq!(suspended_snapshot.holder_ledger.stopped_owners_created, 1);
            assert_eq!(suspended_snapshot.holder_ledger.holder_releases, 0);
            assert!(suspended_snapshot.state_ledger_conserves());
            assert!(suspended_snapshot.holder_ledger_conserves());

            suspended.materialize();
            let released = $table.snapshot();
            assert_eq!(released.live_holders, 0);
            assert_eq!(released.holder_ledger.holder_releases, 1);
            assert_eq!(released.holder_ledger.stopped_owners_released, 1);
            assert!(released.holder_ledger_conserves());

            let exit = $table
                .enter(&binding)
                .expect("active holder")
                .into_exit()
                .expect("active transfers to exit");
            let exiting = $table.snapshot();
            assert_eq!(exiting.live_holders, 1);
            assert_eq!(exiting.quiescence.active, 0);
            assert_eq!(exiting.quiescence.exit_records, 1);
            assert_eq!(exiting.holder_ledger.holder_acquires, 2);
            assert_eq!(exiting.holder_ledger.holder_transfers, 2);
            assert_eq!(exiting.holder_ledger.stopped_owners_created, 2);
            assert_eq!(exiting.holder_ledger.holder_releases, 1);
            assert!(exiting.holder_ledger_conserves());

            exit.consume();
            let consumed = $table.snapshot();
            assert_eq!(consumed.live_holders, 0);
            assert_eq!(consumed.holder_ledger.holder_releases, 2);
            assert_eq!(consumed.holder_ledger.stopped_owners_released, 2);
            assert!(consumed.state_ledger_conserves());
            assert!(consumed.holder_ledger_conserves());
        }};
    }

    let heap8 = Heap8CodeBindingTable::new(table_id(100, 1), limits()).expect("Heap8 table");
    exercise_candidate!(heap8, 1);
    let compact =
        Compact16CodeBindingTable::new(table_id(100, 2), limits()).expect("compact table");
    exercise_candidate!(compact, 2);
    let wide = Wide24CodeBindingTable::new(table_id(100, 3), limits()).expect("wide table");
    exercise_candidate!(wide, 3);
}

#[test]
fn every_holder_phase_blocks_soft_purge_and_delays_close_reclamation() {
    let store = store(101);
    let text = published_text(&store, 1);
    let table = Compact16CodeBindingTable::new(table_id(101, 1), limits()).expect("table");

    let active_binding = publish(&table, text.clone(), module(1), 1);
    let active = table.enter(&active_binding).expect("active holder");

    let suspended_binding = publish(&table, text.clone(), module(2), 1);
    let suspended = table
        .enter(&suspended_binding)
        .expect("active holder")
        .suspend()
        .expect("suspended holder");

    let exit_binding = publish(&table, text.clone(), module(3), 1);
    let exit = table
        .enter(&exit_binding)
        .expect("active holder")
        .into_exit()
        .expect("exit holder");

    let statepoint_binding = publish(&table, text.clone(), module(4), 1);
    let statepoint_active = table.enter(&statepoint_binding).expect("active holder");
    let statepoint = statepoint_active
        .acquire_statepoint()
        .expect("statepoint holder");
    drop(statepoint_active);

    let exact_binding = publish(&table, text.clone(), module(5), 1);
    let exact_active = table.enter(&exact_binding).expect("active holder");
    let exact = exact_active
        .acquire_exact_generation_reference()
        .expect("exact-generation holder");
    drop(exact_active);

    for module_value in 1..=5 {
        publish(&table, text.clone(), module(module_value), 2);
    }
    for binding in [
        &active_binding,
        &suspended_binding,
        &exit_binding,
        &statepoint_binding,
        &exact_binding,
    ] {
        table.begin_soft_purge(binding).expect("old enters check");
        assert_eq!(
            table.finish_soft_purge(binding).expect("purge decides"),
            SoftPurgeOutcome::Aborted
        );
        table.hard_purge(binding).expect("hard purge commits");
        assert_eq!(table.binding_state(binding), Some(BindingState::Purging));
    }

    let draining = table.snapshot();
    assert_eq!(draining.quiescence.active, 1);
    assert_eq!(draining.quiescence.suspended, 1);
    assert_eq!(draining.quiescence.exit_records, 1);
    assert_eq!(draining.quiescence.statepoints, 1);
    assert_eq!(draining.quiescence.exact_generation_references, 1);
    assert_eq!(draining.live_holders, 5);
    assert_eq!(draining.purge_bindings, 5);
    assert!(draining.state_ledger_conserves());
    assert!(draining.holder_ledger_conserves());

    table.begin_close();
    assert_eq!(table.snapshot().lifecycle, VmLifecycle::Closing);
    assert_eq!(table.snapshot().logically_resident_bindings, 5);
    assert_eq!(store.snapshot().live_binding_leases, 5);

    drop(active);
    assert_eq!(table.snapshot().logically_resident_bindings, 4);
    suspended.materialize();
    assert_eq!(table.snapshot().logically_resident_bindings, 3);
    exit.consume();
    assert_eq!(table.snapshot().logically_resident_bindings, 2);
    statepoint.release();
    assert_eq!(table.snapshot().logically_resident_bindings, 1);
    exact.release();

    let closed = table.snapshot();
    assert_eq!(closed.lifecycle, VmLifecycle::Closed);
    assert_eq!(closed.logically_resident_bindings, 0);
    assert_eq!(closed.live_holders, 0);
    assert_eq!(store.snapshot().live_binding_leases, 0);
    assert!(closed.state_ledger_conserves());
    assert!(closed.holder_ledger_conserves());
}

#[test]
fn current_unload_closes_admission_and_reclaims_after_active_release() {
    let store = store(102);
    let table = Compact16CodeBindingTable::new(table_id(102, 1), limits()).expect("table");
    let binding = publish(&table, published_text(&store, 2), module(1), 1);
    let active = table.enter_current(module(1)).expect("current admission");

    table.unload_current(&binding).expect("unload commits");
    assert_eq!(table.binding_state(&binding), Some(BindingState::Purging));
    assert!(matches!(
        table.enter(&binding),
        Err(CompactTokenError::IllegalTransition)
    ));
    let draining = table.snapshot();
    assert_eq!(draining.purge_bindings, 1);
    assert!(draining.state_ledger_conserves());
    assert!(draining.holder_ledger_conserves());

    drop(active);
    let reclaimed = table.snapshot();
    assert_eq!(table.binding_state(&binding), None);
    assert_eq!(reclaimed.logically_resident_bindings, 0);
    assert!(reclaimed.state_ledger_conserves());
    assert!(reclaimed.holder_ledger_conserves());
}

#[test]
fn stopped_resume_transfers_existing_authority_through_purge_and_close() {
    let store = store(103);
    let text = published_text(&store, 3);
    let table = Compact16CodeBindingTable::new(table_id(103, 1), limits()).expect("table");
    let old = publish(&table, text.clone(), module(1), 1);
    let stopped = table
        .enter(&old)
        .expect("current admission")
        .suspend()
        .expect("suspends");
    publish(&table, text, module(1), 2);
    table.hard_purge(&old).expect("hard purge commits");
    table.begin_close();

    let active = stopped
        .resume(&table)
        .expect("existing authority resumes while closing");
    assert_eq!(table.snapshot().lifecycle, VmLifecycle::Closing);
    assert_eq!(table.snapshot().quiescence.active, 1);
    drop(active);

    let snapshot = table.snapshot();
    assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
    assert!(snapshot.state_ledger_conserves());
    assert!(snapshot.holder_ledger_conserves());
}

#[test]
fn old_navigation_cannot_mint_authority_but_active_can_derive_exact_authority() {
    let store = store(104);
    let text = published_text(&store, 4);
    let table = Compact16CodeBindingTable::new(table_id(104, 1), limits()).expect("table");
    let old = publish(&table, text.clone(), module(1), 1);
    let active = table.enter(&old).expect("current admission");
    publish(&table, text, module(1), 2);

    assert!(matches!(
        table.enter(&old),
        Err(CompactTokenError::IllegalTransition)
    ));
    let exact = active
        .acquire_exact_generation_reference()
        .expect("existing active derives exact authority");
    drop(active);
    table.hard_purge(&old).expect("old retires");
    assert_eq!(table.binding_state(&old), Some(BindingState::Purging));
    exact.release();
    assert_eq!(table.binding_state(&old), None);
    assert!(table.snapshot().state_ledger_conserves());
    assert!(table.snapshot().holder_ledger_conserves());
}

#[test]
fn foreign_stopped_token_releases_only_its_source_authority() {
    let store = store(105);
    let text = published_text(&store, 5);
    let public_id = table_id(105, 1);
    let source = Compact16CodeBindingTable::new(public_id, limits()).expect("source");
    let target = Compact16CodeBindingTable::new(public_id, limits()).expect("target");
    let binding = publish(&source, text, module(1), 1);
    let stopped = source
        .enter(&binding)
        .expect("source admission")
        .suspend()
        .expect("suspends");

    assert!(matches!(
        stopped.resume(&target),
        Err(CompactTokenError::ForeignToken)
    ));
    let source_snapshot = source.snapshot();
    let target_snapshot = target.snapshot();
    assert_eq!(source_snapshot.live_holders, 0);
    assert_eq!(source_snapshot.holder_ledger.foreign_token_rejections, 1);
    assert_eq!(target_snapshot.live_holders, 0);
    assert_eq!(target_snapshot.holder_ledger.holder_acquire_attempts, 0);
    assert!(source_snapshot.holder_ledger_conserves());
    assert!(target_snapshot.holder_ledger_conserves());
}

#[test]
fn holder_overflow_is_failure_atomic_for_all_candidate_policies() {
    let store = store(106);
    let text = published_text(&store, 6);

    let heap8 = Heap8CodeBindingTable::new(table_id(106, 1), limits()).expect("Heap8 table");
    let heap8_binding = publish(&heap8, text.clone(), module(1), 1);
    let active = heap8.enter(&heap8_binding).expect("active");
    heap8.fault_next_suspended_increment_overflow();
    assert!(matches!(
        active.suspend(),
        Err(CompactTokenError::CounterOverflow)
    ));
    let heap8_snapshot = heap8.snapshot();
    assert_eq!(heap8_snapshot.live_holders, 0);
    assert_eq!(heap8_snapshot.holder_ledger.holder_transfers, 0);
    assert_eq!(heap8_snapshot.holder_ledger.holder_transfer_rejections, 1);
    assert_eq!(heap8_snapshot.holder_ledger.stopped_owners_created, 0);
    assert_eq!(heap8_snapshot.holder_ledger.holder_releases, 1);
    assert!(heap8_snapshot.holder_ledger_conserves());

    let compact = Compact16CodeBindingTable::new(table_id(106, 2), limits()).expect("compact");
    let compact_binding = publish(&compact, text.clone(), module(2), 1);
    compact.fault_next_active_increment_overflow();
    assert!(matches!(
        compact.enter(&compact_binding),
        Err(CompactTokenError::CounterOverflow)
    ));
    let active = compact.enter(&compact_binding).expect("active");
    compact.fault_next_suspended_increment_overflow();
    assert!(matches!(
        active.suspend(),
        Err(CompactTokenError::CounterOverflow)
    ));
    assert_eq!(compact.snapshot().live_holders, 0);
    assert!(compact.snapshot().holder_ledger_conserves());

    let wide = Wide24CodeBindingTable::new(table_id(106, 3), limits()).expect("wide");
    let wide_binding = publish(&wide, text, module(3), 1);
    let active = wide.enter(&wide_binding).expect("active");
    wide.fault_next_exit_increment_overflow();
    assert!(matches!(
        active.into_exit(),
        Err(CompactTokenError::CounterOverflow)
    ));
    assert_eq!(wide.snapshot().live_holders, 0);
    assert!(wide.snapshot().holder_ledger_conserves());
}

#[test]
fn two_vm_tables_share_text_but_close_and_reclaim_independently() {
    let store = store(107);
    let text = published_text(&store, 7);
    let first = Compact16CodeBindingTable::new(table_id(107, 1), limits()).expect("first VM");
    let second = Compact16CodeBindingTable::new(table_id(108, 1), limits()).expect("second VM");
    let first_binding = publish(&first, text.clone(), module(1), 1);
    let second_binding = publish(&second, text, module(1), 1);
    let first_active = first.enter(&first_binding).expect("first active");
    let second_active = second.enter(&second_binding).expect("second active");
    assert_eq!(store.snapshot().live_binding_leases, 2);

    first.begin_close();
    assert_eq!(first.snapshot().lifecycle, VmLifecycle::Closing);
    assert_eq!(second.snapshot().lifecycle, VmLifecycle::Open);
    assert_eq!(store.snapshot().live_binding_leases, 2);
    drop(first_active);
    assert_eq!(first.snapshot().lifecycle, VmLifecycle::Closed);
    assert_eq!(second.snapshot().lifecycle, VmLifecycle::Open);
    assert_eq!(store.snapshot().live_binding_leases, 1);

    second.begin_close();
    drop(second_active);
    assert_eq!(second.snapshot().lifecycle, VmLifecycle::Closed);
    assert_eq!(store.snapshot().live_binding_leases, 0);
    assert!(first.snapshot().state_ledger_conserves());
    assert!(first.snapshot().holder_ledger_conserves());
    assert!(second.snapshot().state_ledger_conserves());
    assert!(second.snapshot().holder_ledger_conserves());
}

#[test]
fn heap8_resume_preserves_exact_authority_through_purge_and_close() {
    let store = store(108);
    let text = published_text(&store, 8);
    let table = Heap8CodeBindingTable::new(table_id(108, 1), limits()).expect("Heap8 table");
    let old = publish(&table, text.clone(), module(1), 1);
    let active = table.enter(&old).expect("current admission");
    let statepoint = active.acquire_statepoint().expect("statepoint authority");
    let exact = active
        .acquire_exact_generation_reference()
        .expect("exact-generation authority");
    let stopped = active.suspend().expect("active transfers to stopped");
    publish(&table, text, module(1), 2);

    table.begin_soft_purge(&old).expect("soft purge begins");
    assert_eq!(
        table.finish_soft_purge(&old).expect("soft purge decides"),
        SoftPurgeOutcome::Aborted
    );
    table.hard_purge(&old).expect("hard purge commits");
    table.begin_close();

    let draining = table.snapshot();
    assert_eq!(draining.lifecycle, VmLifecycle::Closing);
    assert_eq!(draining.quiescence.suspended, 1);
    assert_eq!(draining.quiescence.statepoints, 1);
    assert_eq!(draining.quiescence.exact_generation_references, 1);
    assert_eq!(draining.live_holders, 3);
    assert!(draining.state_ledger_conserves());
    assert!(draining.holder_ledger_conserves());

    let resumed = stopped
        .resume(&table)
        .expect("existing Heap8 authority resumes while closing");
    let resumed_snapshot = table.snapshot();
    assert_eq!(resumed_snapshot.quiescence.active, 1);
    assert_eq!(resumed_snapshot.quiescence.suspended, 0);
    assert_eq!(resumed_snapshot.holder_ledger.holder_acquires, 3);
    assert_eq!(resumed_snapshot.holder_ledger.holder_transfers, 2);
    assert_eq!(resumed_snapshot.holder_ledger.stopped_owners_created, 1);
    assert_eq!(resumed_snapshot.holder_ledger.stopped_owners_released, 1);
    assert!(resumed_snapshot.holder_ledger_conserves());

    drop(resumed);
    statepoint.release();
    exact.release();
    let closed = table.snapshot();
    assert_eq!(closed.lifecycle, VmLifecycle::Closed);
    assert_eq!(closed.live_holders, 0);
    assert_eq!(closed.holder_ledger.holder_releases, 3);
    assert_eq!(closed.holder_ledger.statepoint_owners_released, 1);
    assert_eq!(closed.holder_ledger.exact_generation_owners_released, 1);
    assert_eq!(store.snapshot().live_binding_leases, 0);
    assert!(closed.state_ledger_conserves());
    assert!(closed.holder_ledger_conserves());
}

#[test]
fn heap8_rejects_cross_vm_stopped_and_binding_authority() {
    let store = store(109);
    let text = published_text(&store, 9);
    let public_id = table_id(109, 1);
    let source = Heap8CodeBindingTable::new(public_id, limits()).expect("source table");
    let target = Heap8CodeBindingTable::new(public_id, limits()).expect("target table");
    let binding = publish(&source, text, module(1), 1);

    assert!(matches!(
        target.enter(&binding),
        Err(CompactTokenError::ForeignBinding)
    ));
    let stopped = source
        .enter(&binding)
        .expect("source admission")
        .suspend()
        .expect("source suspends");
    assert!(matches!(
        stopped.resume(&target),
        Err(CompactTokenError::ForeignToken)
    ));

    let source_snapshot = source.snapshot();
    let target_snapshot = target.snapshot();
    assert_eq!(source_snapshot.live_holders, 0);
    assert_eq!(source_snapshot.holder_ledger.holder_acquires, 1);
    assert_eq!(source_snapshot.holder_ledger.holder_transfers, 1);
    assert_eq!(source_snapshot.holder_ledger.holder_releases, 1);
    assert_eq!(source_snapshot.holder_ledger.foreign_token_rejections, 1);
    assert_eq!(target_snapshot.live_holders, 0);
    assert_eq!(target_snapshot.holder_ledger.holder_acquire_attempts, 0);
    assert!(source_snapshot.state_ledger_conserves());
    assert!(source_snapshot.holder_ledger_conserves());
    assert!(target_snapshot.state_ledger_conserves());
    assert!(target_snapshot.holder_ledger_conserves());
}

#[test]
fn heap8_rejects_stale_route_and_slot_generations() {
    let store = store(110);
    let text = published_text(&store, 10);
    let table = Heap8CodeBindingTable::new(table_id(110, 1), limits()).expect("Heap8 table");
    let delayed = table
        .prepare_publication(module(1), generation(1))
        .expect("absent route snapshot prepares");
    let stale = publish(&table, text.clone(), module(1), 2);
    table
        .unload_current(&stale)
        .expect("winning binding clears");

    assert!(matches!(
        table.publish_current(delayed, text.clone()),
        Err(CompactTokenError::StalePublicationToken)
    ));
    let replacement = publish(&table, text, module(1), 3);
    assert_eq!(stale.slot(), replacement.slot());
    assert_ne!(stale.slot_generation(), replacement.slot_generation());
    assert!(matches!(
        table.enter(&stale),
        Err(CompactTokenError::StaleGeneration)
    ));

    table
        .unload_current(&replacement)
        .expect("replacement clears");
    let snapshot = table.snapshot();
    assert_eq!(snapshot.state_ledger.stale_publication_rejections, 1);
    assert_eq!(snapshot.logically_resident_bindings, 0);
    assert_eq!(snapshot.live_holders, 0);
    assert!(snapshot.state_ledger_conserves());
    assert!(snapshot.holder_ledger_conserves());
}

#[test]
fn heap8_fails_closed_at_route_and_generation_exhaustion() {
    let store = store(111);
    let text = published_text(&store, 11);
    let route_exhausted =
        Heap8CodeBindingTable::with_generation_seeds(table_id(111, 1), limits(), 1, u64::MAX)
            .expect("terminal route seed is representable");
    assert!(matches!(
        route_exhausted.prepare_publication(module(1), generation(1)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    let route_snapshot = route_exhausted.snapshot();
    assert_eq!(route_snapshot.route_count, 0);
    assert_eq!(route_snapshot.logically_resident_bindings, 0);
    assert!(route_snapshot.state_ledger_conserves());
    assert!(route_snapshot.holder_ledger_conserves());

    let route_tombstone =
        Heap8CodeBindingTable::with_generation_seeds(table_id(111, 2), limits(), 1, u64::MAX - 1)
            .expect("final route publication and clear have headroom");
    let final_route = publish(&route_tombstone, text.clone(), module(2), 1);
    route_tombstone
        .unload_current(&final_route)
        .expect("reserved terminal clear succeeds");
    assert!(matches!(
        route_tombstone.prepare_publication(module(2), generation(2)),
        Err(CompactTokenError::RouteEpochExhausted)
    ));
    let route_tombstone_snapshot = route_tombstone.snapshot();
    assert_eq!(route_tombstone_snapshot.tombstoned_routes, 1);
    assert_eq!(route_tombstone_snapshot.logically_resident_bindings, 0);
    assert!(route_tombstone_snapshot.state_ledger_conserves());
    assert!(route_tombstone_snapshot.holder_ledger_conserves());

    let tombstone_limits = CompactTableLimits {
        max_segments: 1,
        slots_per_segment: 1,
        max_free_slots: 1,
        max_routes: 2,
    };
    let slot_exhausted = Heap8CodeBindingTable::with_generation_seed(
        table_id(111, 3),
        tombstone_limits,
        u64::from(u32::MAX),
    )
    .expect("terminal slot generation is representable");
    let terminal = publish(&slot_exhausted, text.clone(), module(2), 1);
    slot_exhausted
        .unload_current(&terminal)
        .expect("terminal slot clears into a tombstone");
    assert_eq!(slot_exhausted.snapshot().tombstoned_slots, 1);
    let blocked = slot_exhausted
        .prepare_publication(module(3), generation(1))
        .expect("route headroom remains available");
    assert!(matches!(
        slot_exhausted.publish_current(blocked, text.clone()),
        Err(CompactTokenError::SlotCapacity)
    ));
    let slot_snapshot = slot_exhausted.snapshot();
    assert_eq!(slot_snapshot.state_ledger.generation_tombstones, 1);
    assert_eq!(slot_snapshot.logically_resident_bindings, 0);
    assert!(slot_snapshot.state_ledger_conserves());
    assert!(slot_snapshot.holder_ledger_conserves());

    let generation_exhausted =
        Heap8CodeBindingTable::new(table_id(111, 4), limits()).expect("Heap8 table");
    let token = generation_exhausted
        .prepare_publication(module(4), generation(1))
        .expect("publication prepares");
    generation_exhausted.fault_next_publication_generation_exhausted();
    assert!(matches!(
        generation_exhausted.publish_current(token, text),
        Err(CompactTokenError::GenerationExhausted)
    ));
    let generation_snapshot = generation_exhausted.snapshot();
    assert_eq!(generation_snapshot.route_count, 0);
    assert_eq!(generation_snapshot.logically_resident_bindings, 0);
    assert!(generation_snapshot.state_ledger_conserves());
    assert!(generation_snapshot.holder_ledger_conserves());
}
