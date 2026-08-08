//! Holder-lifetime tests for compact publication authority.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingState, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, Compact16ExactGenerationLease, Compact16ExitLease,
    Compact16StatepointLease, Compact16SuspendedLease, CompactTableLimits, CompactTokenError,
    ModuleGeneration, ModuleId, NativeTextMemory, ShareableTextIdentity, SoftPurgeOutcome,
    TextArtifactRef, TextArtifactStore, TextBacking, TextStoreId, TextStoreLimits, VmDomainId,
    VmLifecycle, Wide24CodeBindingTable, Wide24ExactGenerationLease, Wide24ExitLease,
    Wide24StatepointLease, Wide24SuspendedLease,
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
fn holder_overflow_is_failure_atomic_for_compact_and_wide_policies() {
    let store = store(106);
    let text = published_text(&store, 6);

    let compact = Compact16CodeBindingTable::new(table_id(106, 1), limits()).expect("compact");
    let compact_binding = publish(&compact, text.clone(), module(1), 1);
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

    let wide = Wide24CodeBindingTable::new(table_id(106, 2), limits()).expect("wide");
    let wide_binding = publish(&wide, text, module(2), 1);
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
