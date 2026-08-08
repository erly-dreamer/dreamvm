//! Loom models for compact holder admission, transfer, and retirement.

#![cfg(feature = "code-lifetime-tournament-loom")]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingState, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, CompactBindingRef, CompactCodeBindingTable, CompactTableLimits,
    CompactTokenError, CompactTokenPolicy, Heap8CodeBindingTable, ModuleGeneration, ModuleId,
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
                backend: "compact-holder-loom".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-holder-loom".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xf1; 32]),
                bif_abi: Fingerprint::new([0xf2; 32]),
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

fn table_id(vm: u64) -> BindingTableId {
    BindingTableId::new(VmDomainId::new(nonzero(vm)), nonzero(1))
}

fn limits() -> CompactTableLimits {
    CompactTableLimits {
        max_segments: 1,
        slots_per_segment: 4,
        max_free_slots: 4,
        max_routes: 2,
    }
}

fn module(value: u64) -> ModuleId {
    ModuleId::new(nonzero(value))
}

fn generation(value: u64) -> ModuleGeneration {
    ModuleGeneration::new(nonzero(value))
}

fn publish<P: CompactTokenPolicy>(
    table: &CompactCodeBindingTable<P>,
    text: TextArtifactRef,
    module: ModuleId,
    generation_value: u64,
) -> CompactBindingRef<P> {
    let token = table
        .prepare_publication(module, generation(generation_value))
        .expect("model publication prepares");
    table
        .publish_current(token, text)
        .expect("model publication commits")
}

fn assert_memory_conserves<P: CompactTokenPolicy>(table: &CompactCodeBindingTable<P>) {
    let memory = table.memory_snapshot().expect("checked memory snapshot");
    assert!(memory.conserves());
}

#[test]
fn close_racing_current_admission_never_admits_after_close() {
    loom::model(|| {
        let store = store(201);
        let table =
            Arc::new(Compact16CodeBindingTable::new(table_id(201), limits()).expect("model table"));
        let binding = publish(&table, published_text(&store, 1), module(1), 1);
        let admitting_table = Arc::clone(&table);
        let closing_table = Arc::clone(&table);

        let admission = thread::spawn(move || match admitting_table.enter(&binding) {
            Ok(active) => {
                drop(active);
                true
            }
            Err(CompactTokenError::VmClosing) => false,
            Err(error) => panic!("unexpected admission result: {error}"),
        });
        let close = thread::spawn(move || closing_table.begin_close());
        let _admitted_before_close = admission.join().expect("admission joins");
        close.join().expect("close joins");

        let snapshot = table.snapshot();
        assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
        assert_eq!(snapshot.logically_resident_bindings, 0);
        assert_eq!(store.snapshot().live_binding_leases, 0);
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn resume_racing_hard_purge_preserves_authority_until_release() {
    loom::model(|| {
        let store = store(202);
        let text = published_text(&store, 2);
        let table =
            Arc::new(Compact16CodeBindingTable::new(table_id(202), limits()).expect("model table"));
        let old = publish(&table, text.clone(), module(1), 1);
        let stopped = table
            .enter(&old)
            .expect("current admission")
            .suspend()
            .expect("suspends");
        let current = publish(&table, text, module(1), 2);
        let resume_table = Arc::clone(&table);
        let purge_table = Arc::clone(&table);
        let purge_binding = old.clone();

        let resume = thread::spawn(move || {
            let active = stopped
                .resume(&resume_table)
                .expect("existing authority resumes");
            drop(active);
        });
        let purge = thread::spawn(move || {
            purge_table
                .hard_purge(&purge_binding)
                .expect("hard purge commits");
        });
        resume.join().expect("resume joins");
        purge.join().expect("purge joins");

        assert_eq!(table.binding_state(&old), None);
        table.unload_current(&current).expect("current clears");
        let snapshot = table.snapshot();
        assert_eq!(snapshot.logically_resident_bindings, 0);
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn reload_racing_current_admission_either_acquires_exact_current_or_rejects_old() {
    loom::model(|| {
        let store = store(203);
        let text = published_text(&store, 3);
        let table =
            Arc::new(Compact16CodeBindingTable::new(table_id(203), limits()).expect("model table"));
        let first = publish(&table, text.clone(), module(1), 1);
        let reload_token = table
            .prepare_publication(module(1), generation(2))
            .expect("reload prepares");
        let admission_table = Arc::clone(&table);
        let publication_table = Arc::clone(&table);
        let admission_binding = first.clone();

        let admission = thread::spawn(move || match admission_table.enter(&admission_binding) {
            Ok(active) => {
                drop(active);
                true
            }
            Err(CompactTokenError::IllegalTransition) => false,
            Err(error) => panic!("unexpected admission result: {error}"),
        });
        let publication = thread::spawn(move || {
            publication_table
                .publish_current(reload_token, text)
                .expect("reload publishes")
        });
        let _admitted_before_reload = admission.join().expect("admission joins");
        let current = publication.join().expect("publication joins");

        assert_eq!(table.binding_state(&first), Some(BindingState::Old));
        table.hard_purge(&first).expect("old clears");
        table.unload_current(&current).expect("current clears");
        let snapshot = table.snapshot();
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn soft_purge_racing_stopped_release_commits_or_aborts_without_losing_authority() {
    loom::model(|| {
        let store = store(204);
        let text = published_text(&store, 4);
        let table =
            Arc::new(Compact16CodeBindingTable::new(table_id(204), limits()).expect("model table"));
        let old = publish(&table, text.clone(), module(1), 1);
        let stopped = table
            .enter(&old)
            .expect("current admission")
            .suspend()
            .expect("suspends");
        let current = publish(&table, text, module(1), 2);
        table.begin_soft_purge(&old).expect("soft check begins");
        let finish_table = Arc::clone(&table);
        let finish_binding = old.clone();
        let resume_table = Arc::clone(&table);

        let finish = thread::spawn(move || {
            finish_table
                .finish_soft_purge(&finish_binding)
                .expect("soft purge decides")
        });
        let resume = thread::spawn(move || {
            let active = stopped
                .resume(&resume_table)
                .expect("existing authority resumes");
            drop(active);
        });
        let outcome = finish.join().expect("finish joins");
        resume.join().expect("resume joins");

        match outcome {
            SoftPurgeOutcome::Committed => assert_eq!(table.binding_state(&old), None),
            SoftPurgeOutcome::Aborted => {
                assert_eq!(table.binding_state(&old), Some(BindingState::Old));
                table.hard_purge(&old).expect("aborted old clears");
            }
        }
        table.unload_current(&current).expect("current clears");
        let snapshot = table.snapshot();
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn opaque_authority_release_racing_close_completes_once() {
    loom::model(|| {
        let store = store(205);
        let text = published_text(&store, 5);
        let table =
            Arc::new(Compact16CodeBindingTable::new(table_id(205), limits()).expect("model table"));
        let statepoint_binding = publish(&table, text.clone(), module(1), 1);
        let statepoint_active = table.enter(&statepoint_binding).expect("statepoint active");
        let statepoint = statepoint_active
            .acquire_statepoint()
            .expect("statepoint authority");
        drop(statepoint_active);
        let exact_binding = publish(&table, text, module(2), 1);
        let exact_active = table.enter(&exact_binding).expect("exact active");
        let exact = exact_active
            .acquire_exact_generation_reference()
            .expect("exact authority");
        drop(exact_active);
        let closing_table = Arc::clone(&table);

        let release = thread::spawn(move || {
            statepoint.release();
            exact.release();
        });
        let close = thread::spawn(move || closing_table.begin_close());
        release.join().expect("release joins");
        close.join().expect("close joins");

        let snapshot = table.snapshot();
        assert_eq!(snapshot.lifecycle, VmLifecycle::Closed);
        assert_eq!(snapshot.state_ledger.close_completions, 1);
        assert_eq!(snapshot.live_holders, 0);
        assert_eq!(store.snapshot().live_binding_leases, 0);
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn heap8_resume_racing_hard_purge_preserves_exactly_one_holder() {
    loom::model(|| {
        let store = store(206);
        let text = published_text(&store, 6);
        let table =
            Arc::new(Heap8CodeBindingTable::new(table_id(206), limits()).expect("Heap8 table"));
        let old = publish(&table, text.clone(), module(1), 1);
        let stopped = table
            .enter(&old)
            .expect("current admission")
            .suspend()
            .expect("Heap8 suspends");
        let current = publish(&table, text, module(1), 2);
        let resume_table = Arc::clone(&table);
        let purge_table = Arc::clone(&table);
        let purge_binding = old.clone();

        let resume = thread::spawn(move || {
            let active = stopped
                .resume(&resume_table)
                .expect("existing Heap8 authority resumes");
            drop(active);
        });
        let purge = thread::spawn(move || {
            purge_table
                .hard_purge(&purge_binding)
                .expect("hard purge commits");
        });
        resume.join().expect("resume joins");
        purge.join().expect("purge joins");

        assert_eq!(table.binding_state(&old), None);
        table.unload_current(&current).expect("current clears");
        let snapshot = table.snapshot();
        assert_eq!(snapshot.live_holders, 0);
        assert_eq!(snapshot.holder_ledger.holder_acquires, 1);
        assert_eq!(snapshot.holder_ledger.holder_transfers, 2);
        assert_eq!(snapshot.holder_ledger.holder_releases, 1);
        assert_eq!(snapshot.holder_ledger.stopped_owners_created, 1);
        assert_eq!(snapshot.holder_ledger.stopped_owners_released, 1);
        assert_eq!(snapshot.logically_resident_bindings, 0);
        assert!(snapshot.state_ledger_conserves());
        assert!(snapshot.holder_ledger_conserves());
        assert_memory_conserves(&table);
    });
}

#[test]
fn heap8_foreign_resume_racing_source_close_releases_source_once() {
    loom::model(|| {
        let store = store(207);
        let public_id = table_id(207);
        let source =
            Arc::new(Heap8CodeBindingTable::new(public_id, limits()).expect("source table"));
        let target =
            Arc::new(Heap8CodeBindingTable::new(public_id, limits()).expect("target table"));
        let binding = publish(&source, published_text(&store, 7), module(1), 1);
        let stopped = source
            .enter(&binding)
            .expect("source admission")
            .suspend()
            .expect("source suspends");
        let closing_source = Arc::clone(&source);
        let foreign_target = Arc::clone(&target);

        let close = thread::spawn(move || closing_source.begin_close());
        let foreign = thread::spawn(move || match stopped.resume(&foreign_target) {
            Err(error) => error,
            Ok(active) => {
                drop(active);
                panic!("foreign Heap8 authority authenticated")
            }
        });
        close.join().expect("close joins");
        assert_eq!(
            foreign.join().expect("foreign resume joins"),
            CompactTokenError::ForeignToken
        );

        let source_snapshot = source.snapshot();
        let target_snapshot = target.snapshot();
        assert_eq!(source_snapshot.lifecycle, VmLifecycle::Closed);
        assert_eq!(source_snapshot.live_holders, 0);
        assert_eq!(source_snapshot.holder_ledger.holder_acquires, 1);
        assert_eq!(source_snapshot.holder_ledger.holder_transfers, 1);
        assert_eq!(source_snapshot.holder_ledger.holder_releases, 1);
        assert_eq!(source_snapshot.holder_ledger.foreign_token_rejections, 1);
        assert_eq!(target_snapshot.lifecycle, VmLifecycle::Open);
        assert_eq!(target_snapshot.live_holders, 0);
        assert_eq!(target_snapshot.holder_ledger.holder_acquire_attempts, 0);
        assert_eq!(store.snapshot().live_binding_leases, 0);
        assert!(source_snapshot.state_ledger_conserves());
        assert!(source_snapshot.holder_ledger_conserves());
        assert!(target_snapshot.state_ledger_conserves());
        assert!(target_snapshot.holder_ledger_conserves());
        assert_memory_conserves(&source);
        assert_memory_conserves(&target);
    });
}
