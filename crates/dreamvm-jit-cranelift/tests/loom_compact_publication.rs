//! Loom models for compact publication and route authority.

#![cfg(feature = "code-lifetime-tournament-loom")]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingTableId, BuildRequest, CanonicalDefinitionClosure, Compact16CodeBindingTable,
    CompactRouteEpochState, CompactTableLimits, CompactTokenError, ModuleGeneration, ModuleId,
    NativeTextMemory, ShareableTextIdentity, SoftPurgeOutcome, TextArtifactRef, TextArtifactStore,
    TextBacking, TextStoreId, TextStoreLimits, VmDomainId, VmLifecycle,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};
use loom::sync::Arc;
use loom::thread;

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("model identity is nonzero")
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
                backend: "compact-publication-loom".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-publication-loom".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xd1; 32]),
                bif_abi: Fingerprint::new([0xd2; 32]),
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
    .expect("model store has valid capacities")
}

fn published_text(store: &TextArtifactStore, seed: u8) -> TextArtifactRef {
    let permit = match store.request_build(identity(seed), 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("model build admitted"),
    };
    permit
        .publish(NativeTextMemory {
            backing: TextBacking::JitArenaShadow,
            text_bytes: 128,
            descriptor_bytes: 8,
            source_map_bytes: 8,
            relocation_bytes: 8,
        })
        .expect("model text publishes")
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
        .expect("model publication prepares");
    table
        .publish_current(token, text)
        .expect("model publication commits")
}

#[test]
fn competing_absent_tokens_commit_once_without_route_aba() {
    loom::model(|| {
        let store = store(21, 2);
        let table = Arc::new(
            Compact16CodeBindingTable::new(table_id(21, 1), limits(1, 1))
                .expect("model table is valid"),
        );
        let first_token = table
            .prepare_publication(module(1), generation(1))
            .expect("first token prepares");
        let second_token = table
            .prepare_publication(module(1), generation(2))
            .expect("second token prepares from same absent snapshot");
        let first_table = Arc::clone(&table);
        let second_table = Arc::clone(&table);
        let first_text = published_text(&store, 1);
        let second_text = published_text(&store, 2);

        let first = thread::spawn(move || first_table.publish_current(first_token, first_text));
        let second = thread::spawn(move || second_table.publish_current(second_token, second_text));
        let first = first.join().expect("first thread joins");
        let second = second.join().expect("second thread joins");

        let winner = match (first, second) {
            (Ok(binding), Err(CompactTokenError::StalePublicationToken))
            | (Err(CompactTokenError::StalePublicationToken), Ok(binding)) => binding,
            result => panic!("one exact absent snapshot must win: {result:?}"),
        };
        assert_eq!(store.snapshot().live_binding_leases, 1);
        table.unload_current(&winner).expect("winner clears");
        assert_eq!(store.snapshot().live_binding_leases, 0);
        let snapshot = table.snapshot();
        assert_eq!(snapshot.state_ledger.publications, 1);
        assert_eq!(snapshot.state_ledger.stale_publication_rejections, 1);
        assert!(snapshot.state_ledger_conserves());
    });
}

#[test]
fn close_racing_publication_revalidates_after_text_lease_acquisition() {
    loom::model(|| {
        let store = store(22, 1);
        let table = Arc::new(
            Compact16CodeBindingTable::new(table_id(22, 1), limits(1, 1))
                .expect("model table is valid"),
        );
        let token = table
            .prepare_publication(module(2), generation(1))
            .expect("token prepares");
        let text = published_text(&store, 3);
        let publishing_table = Arc::clone(&table);
        let closing_table = Arc::clone(&table);

        let publisher = thread::spawn(move || publishing_table.publish_current(token, text));
        let closer = thread::spawn(move || closing_table.begin_close());
        let publication = publisher.join().expect("publisher joins");
        closer.join().expect("closer joins");

        assert!(matches!(
            publication,
            Ok(_) | Err(CompactTokenError::VmClosing)
        ));
        assert_eq!(store.snapshot().live_binding_leases, 0);
        let snapshot = table.snapshot();
        assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
        assert_eq!(snapshot.logically_resident_bindings, 0);
        assert!(snapshot.state_ledger_conserves());
    });
}

#[test]
fn terminal_replacement_is_rejected_at_prepare_while_clear_races() {
    loom::model(|| {
        let store = store(23, 1);
        let table = Arc::new(
            Compact16CodeBindingTable::with_generation_seeds(
                table_id(23, 1),
                limits(1, 1),
                1,
                u64::MAX - 2,
            )
            .expect("model table is valid"),
        );
        let current = publish(&table, published_text(&store, 4), module(3), 1);
        let preparing_table = Arc::clone(&table);
        let clearing_table = Arc::clone(&table);
        let preparing =
            thread::spawn(move || preparing_table.prepare_publication(module(3), generation(2)));
        let clearing = thread::spawn(move || clearing_table.unload_current(&current));

        assert!(matches!(
            preparing.join().expect("prepare thread joins"),
            Err(CompactTokenError::RouteEpochExhausted)
        ));
        clearing
            .join()
            .expect("clear thread joins")
            .expect("reserved current clear succeeds");
        assert_eq!(
            table.route_epoch_state(module(3)),
            Some(CompactRouteEpochState::Live(nonzero(u64::MAX - 1)))
        );
        assert!(matches!(
            table.prepare_publication(module(3), generation(3)),
            Err(CompactTokenError::RouteEpochExhausted)
        ));
        assert_eq!(store.snapshot().live_binding_leases, 0);
        assert!(table.snapshot().state_ledger_conserves());
    });
}

#[test]
fn replacement_reservation_covers_both_clear_orders() {
    loom::model(|| {
        let store = store(24, 2);
        let table = Arc::new(
            Compact16CodeBindingTable::with_generation_seeds(
                table_id(24, 1),
                limits(2, 1),
                1,
                u64::MAX - 3,
            )
            .expect("model table is valid"),
        );
        let old = publish(&table, published_text(&store, 5), module(4), 1);
        let current = publish(&table, published_text(&store, 6), module(4), 2);
        let old_table = Arc::clone(&table);
        let current_table = Arc::clone(&table);

        let clear_old = thread::spawn(move || old_table.hard_purge(&old));
        let clear_current = thread::spawn(move || current_table.unload_current(&current));
        clear_old
            .join()
            .expect("old clear thread joins")
            .expect("old clear succeeds");
        clear_current
            .join()
            .expect("current clear thread joins")
            .expect("current clear succeeds");

        assert_eq!(
            table.route_epoch_state(module(4)),
            Some(CompactRouteEpochState::Tombstoned)
        );
        assert_eq!(store.snapshot().live_binding_leases, 0);
        assert!(table.snapshot().state_ledger_conserves());
    });
}

#[test]
fn slot_generation_prevents_stale_binding_alias_after_reuse() {
    loom::model(|| {
        let store = store(25, 2);
        let table = Arc::new(
            Compact16CodeBindingTable::new(table_id(25, 1), limits(1, 2))
                .expect("model table is valid"),
        );
        let stale = publish(&table, published_text(&store, 7), module(5), 1);
        let clearing_table = Arc::clone(&table);
        let stale_for_clear = stale.clone();
        let clear = thread::spawn(move || clearing_table.unload_current(&stale_for_clear));
        clear
            .join()
            .expect("clear thread joins")
            .expect("first binding clears");
        let replacement = publish(&table, published_text(&store, 8), module(6), 1);

        assert_eq!(stale.slot(), replacement.slot());
        assert_ne!(stale.slot_generation(), replacement.slot_generation());
        assert_eq!(table.binding_state(&stale), None);
        table
            .unload_current(&replacement)
            .expect("replacement clears");
        assert!(table.snapshot().state_ledger_conserves());
    });
}

#[test]
fn sibling_allocation_never_authenticates_publication_token() {
    loom::model(|| {
        let store = store(26, 1);
        let first = Compact16CodeBindingTable::new(table_id(26, 1), limits(1, 1))
            .expect("first allocation is valid");
        let second = Compact16CodeBindingTable::new(table_id(26, 1), limits(1, 1))
            .expect("second allocation is valid");
        let token = first
            .prepare_publication(module(7), generation(1))
            .expect("source token prepares");

        assert!(matches!(
            second.publish_current(token, published_text(&store, 9)),
            Err(CompactTokenError::ForeignPublicationToken)
        ));
        assert!(!first.snapshot().state_ledger_conserves());
        assert!(second.snapshot().state_ledger_conserves());
    });
}

#[test]
fn close_racing_soft_purge_classifies_the_check_once() {
    loom::model(|| {
        let store = store(27, 2);
        let table = Arc::new(
            Compact16CodeBindingTable::new(table_id(27, 1), limits(2, 1))
                .expect("model table is valid"),
        );
        let old = publish(&table, published_text(&store, 10), module(8), 1);
        let _current = publish(&table, published_text(&store, 11), module(8), 2);
        let purge_table = Arc::clone(&table);
        let close_table = Arc::clone(&table);

        let purge = thread::spawn(move || {
            purge_table.begin_soft_purge(&old)?;
            purge_table.finish_soft_purge(&old)
        });
        let close = thread::spawn(move || close_table.begin_close());
        let purge = purge.join().expect("purge thread joins");
        close.join().expect("close thread joins");

        assert!(matches!(
            purge,
            Ok(SoftPurgeOutcome::Committed) | Err(CompactTokenError::StaleGeneration)
        ));
        let snapshot = table.snapshot();
        assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
        assert!(snapshot.state_ledger_conserves());
    });
}
