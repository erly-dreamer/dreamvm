//! Loom coverage for the RA-7 shadow state machine only.
//!
//! Run with:
//!
//! ```console
//! cargo test -p dreamvm-jit-cranelift \
//!   --features code-lifetime-tournament-loom \
//!   --test loom_code_lifetime_tournament
//! ```

#![cfg(feature = "code-lifetime-tournament-loom")]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    AdmissionFailure, BindingExitKind, BindingMemory, BindingPublicationError, BindingState,
    BindingTableId, BuildRejectReason, BuildRequest, BuildResolution, CanonicalDefinitionClosure,
    CodeBindingTable, ModuleGeneration, ModuleId, NativeTextMemory, ShareableTextIdentity,
    TextArtifactRef, TextArtifactStore, TextBacking, TextStoreId, TextStoreLifecycle,
    TextStoreLimits, VmDomainId, VmLifecycle,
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
                backend: "loom-shadow".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "loom".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xb1; 32]),
                bif_abi: Fingerprint::new([0xb2; 32]),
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

fn memory() -> NativeTextMemory {
    NativeTextMemory {
        backing: TextBacking::JitArenaShadow,
        text_bytes: 128,
        descriptor_bytes: 8,
        source_map_bytes: 8,
        relocation_bytes: 8,
    }
}

fn store(id: u64, max_entries: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries,
            max_bytes: 1_024,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: max_entries.saturating_add(2),
        },
        1,
    )
    .expect("model store has valid fixed capacities")
}

fn published_text(store: &TextArtifactStore, seed: u8) -> TextArtifactRef {
    let permit = match store.request_build(identity(seed), 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("model setup build admitted"),
    };
    permit.publish(memory()).expect("model setup publishes")
}

fn table(vm: u64) -> CodeBindingTable {
    CodeBindingTable::new(BindingTableId::new(
        VmDomainId::new(nonzero(vm)),
        nonzero(1),
    ))
}

fn publish(
    table: &CodeBindingTable,
    text: TextArtifactRef,
    module: ModuleId,
    generation: u64,
) -> dreamvm_jit_cranelift::BindingId {
    let token = table
        .prepare_publication(module, ModuleGeneration::new(nonzero(generation)))
        .expect("model token");
    table
        .publish_current(token, text, BindingMemory::default())
        .expect("model publication")
        .current
}

#[test]
fn same_key_singleflight_conserves() {
    loom::model(|| {
        let store = Arc::new(store(1, 1));
        let first_store = Arc::clone(&store);
        let second_store = Arc::clone(&store);
        let first_identity = identity(1);
        let second_identity = first_identity.clone();
        let first = thread::spawn(
            move || match first_store.request_build(first_identity, 256) {
                BuildRequest::Admitted(permit) => {
                    permit.publish(memory()).expect("winner publishes");
                    1_u8
                }
                BuildRequest::Join(_) => 2,
                BuildRequest::Published(_) => 3,
                BuildRequest::Bypass(_) => 4,
            },
        );
        let second =
            thread::spawn(
                move || match second_store.request_build(second_identity, 256) {
                    BuildRequest::Admitted(permit) => {
                        permit.publish(memory()).expect("winner publishes");
                        1_u8
                    }
                    BuildRequest::Join(_) => 2,
                    BuildRequest::Published(_) => 3,
                    BuildRequest::Bypass(_) => 4,
                },
            );
        let outcomes = [first.join().unwrap(), second.join().unwrap()];
        assert_eq!(outcomes.iter().filter(|outcome| **outcome == 1).count(), 1);
        assert_eq!(outcomes.iter().filter(|outcome| **outcome == 4).count(), 0);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.counters.builders_admitted, 1);
        assert_eq!(
            snapshot.counters.build_joiners + snapshot.counters.published_hits,
            1
        );
        assert_eq!(snapshot.published_entries, 1);
    });
}

#[test]
fn concurrent_different_keys_race_for_one_real_store_slot() {
    loom::model(|| {
        let store = Arc::new(store(8, 1));
        let first_store = Arc::clone(&store);
        let second_store = Arc::clone(&store);
        let first = thread::spawn(move || match first_store.request_build(identity(8), 256) {
            BuildRequest::Admitted(permit) => {
                permit.publish(memory()).expect("winner publishes");
                1_u8
            }
            BuildRequest::Bypass(AdmissionFailure::EntryCap) => 2,
            BuildRequest::Bypass(other) => panic!("unexpected first bypass: {other:?}"),
            BuildRequest::Join(_) | BuildRequest::Published(_) => {
                panic!("different keys cannot join or hit")
            }
        });
        let second = thread::spawn(move || match second_store.request_build(identity(9), 256) {
            BuildRequest::Admitted(permit) => {
                permit.publish(memory()).expect("winner publishes");
                1_u8
            }
            BuildRequest::Bypass(AdmissionFailure::EntryCap) => 2,
            BuildRequest::Bypass(other) => panic!("unexpected second bypass: {other:?}"),
            BuildRequest::Join(_) | BuildRequest::Published(_) => {
                panic!("different keys cannot join or hit")
            }
        });
        let outcomes = [first.join().unwrap(), second.join().unwrap()];
        assert_eq!(outcomes.iter().filter(|outcome| **outcome == 1).count(), 1);
        assert_eq!(outcomes.iter().filter(|outcome| **outcome == 2).count(), 1);
        let snapshot = store.snapshot();
        assert_eq!(snapshot.counters.compile_requests, 2);
        assert_eq!(snapshot.counters.builders_admitted, 1);
        assert_eq!(snapshot.counters.entry_cap_bypasses, 1);
        assert_eq!(snapshot.published_entries, 1);
        assert_eq!(snapshot.peak_entries, 1);
    });
}

#[test]
fn cancellation_and_store_close_resolve_joiners_once() {
    loom::model(|| {
        let store = Arc::new(store(2, 1));
        let permit = match store.request_build(identity(2), 256) {
            BuildRequest::Admitted(permit) => permit,
            _ => panic!("setup build admitted"),
        };
        let join = match store.request_build(identity(2), 256) {
            BuildRequest::Join(join) => join,
            _ => panic!("setup join exists"),
        };
        let closing_store = Arc::clone(&store);
        let cancel = thread::spawn(move || drop(permit));
        let close = thread::spawn(move || closing_store.close());
        cancel.join().unwrap();
        close.join().unwrap();
        assert!(matches!(
            join.resolution(),
            BuildResolution::Rejected(
                BuildRejectReason::Cancelled | BuildRejectReason::StoreClosed
            )
        ));
        let snapshot = store.snapshot();
        assert_eq!(
            snapshot.counters.builder_cancellations + snapshot.counters.close_cancellations,
            1
        );
        assert_eq!(snapshot.lifecycle, TextStoreLifecycle::Closed);
    });
}

#[test]
fn reload_publication_and_current_entry_are_generation_consistent() {
    loom::model(|| {
        let store = store(3, 1);
        let text = published_text(&store, 3);
        let table = Arc::new(table(3));
        let module = ModuleId::new(nonzero(3));
        let first = publish(&table, text.clone(), module, 1);
        let token = table
            .prepare_publication(module, ModuleGeneration::new(nonzero(2)))
            .expect("reload token");
        let publishing_table = Arc::clone(&table);
        let entering_table = Arc::clone(&table);
        let publish_text = text.clone();
        let reload = thread::spawn(move || {
            publishing_table
                .publish_current(token, publish_text, BindingMemory::default())
                .expect("reload publishes")
                .current
        });
        let enter = thread::spawn(move || {
            entering_table
                .enter_external(module)
                .map(|lease| lease.binding())
        });
        let second = reload.join().unwrap();
        let entered = enter.join().unwrap().expect("one current route exists");
        assert!(entered == first || entered == second);
        assert_eq!(table.binding_state(&first), Some(BindingState::Old));
        assert_eq!(table.binding_state(&second), Some(BindingState::Current));
    });
}

#[test]
fn entry_and_suspended_exit_leases_block_purge_until_drop() {
    loom::model(|| {
        let store = store(4, 1);
        let text = published_text(&store, 4);
        let table = Arc::new(table(4));
        let module = ModuleId::new(nonzero(4));
        let binding = publish(&table, text.clone(), module, 1);
        let suspended = table
            .enter_external(module)
            .expect("setup entry")
            .suspend()
            .expect("setup suspension");
        let _current = publish(&table, text, module, 2);
        let purge_table = Arc::clone(&table);
        let resume_table = Arc::clone(&table);
        let purge_binding = binding.clone();
        let resume_binding = binding.clone();
        let purge = thread::spawn(move || {
            purge_table
                .begin_hard_purge(module, ModuleGeneration::new(nonzero(1)))
                .expect("purge starts");
            purge_table
                .retire_if_quiescent(&purge_binding)
                .expect("purge check")
        });
        let resume = thread::spawn(move || {
            let active = suspended.resume().expect("exact binding resumes");
            let exit = active
                .into_exit_record(BindingExitKind::Deopt)
                .expect("exit transfer");
            thread::yield_now();
            exit.consume();
            resume_table.binding_quiescence(&resume_binding)
        });
        let first_retire = purge.join().unwrap();
        let _ = resume.join().unwrap();
        if !first_retire {
            assert!(
                table
                    .retire_if_quiescent(&binding)
                    .expect("eventual quiescence")
            );
        }
        assert_eq!(table.binding_state(&binding), Some(BindingState::Retired));
        table.reclaim(&binding).expect("retired binding reclaims");
    });
}

#[test]
fn shutdown_racing_publication_cannot_leave_a_current_route() {
    loom::model(|| {
        let store = store(5, 1);
        let text = published_text(&store, 5);
        let table = Arc::new(table(5));
        let module = ModuleId::new(nonzero(5));
        let token = table
            .prepare_publication(module, ModuleGeneration::new(nonzero(1)))
            .expect("publication token");
        let publishing_table = Arc::clone(&table);
        let closing_table = Arc::clone(&table);
        let publication = thread::spawn(move || {
            publishing_table.publish_current(token, text, BindingMemory::default())
        });
        let close = thread::spawn(move || closing_table.close_vm());
        let published = publication.join().unwrap();
        close.join().unwrap().expect("VM close succeeds");
        match published {
            Ok(outcome) => {
                assert_eq!(
                    table.binding_state(&outcome.current),
                    Some(BindingState::Purging)
                );
                assert!(
                    table
                        .retire_if_quiescent(&outcome.current)
                        .expect("published binding drains")
                );
                table.reclaim(&outcome.current).expect("binding reclaims");
            }
            Err(BindingPublicationError::VmClosing) => {}
            Err(error) => panic!("unexpected publication result: {error}"),
        }
        assert_eq!(table.snapshot().current_bindings, 0);
        assert_eq!(table.snapshot().lifecycle, VmLifecycle::Closed);
    });
}

#[test]
fn competing_publication_tokens_do_not_aba() {
    loom::model(|| {
        let store = store(6, 1);
        let text = published_text(&store, 6);
        let table = Arc::new(table(6));
        let module = ModuleId::new(nonzero(6));
        let first_token = table
            .prepare_publication(module, ModuleGeneration::new(nonzero(1)))
            .expect("first token");
        let second_token = table
            .prepare_publication(module, ModuleGeneration::new(nonzero(2)))
            .expect("second token");
        let first_table = Arc::clone(&table);
        let second_table = Arc::clone(&table);
        let first_text = text.clone();
        let first = thread::spawn(move || {
            first_table.publish_current(first_token, first_text, BindingMemory::default())
        });
        let second = thread::spawn(move || {
            second_table.publish_current(second_token, text, BindingMemory::default())
        });
        let outcomes = [first.join().unwrap(), second.join().unwrap()];
        assert_eq!(outcomes.iter().filter(|outcome| outcome.is_ok()).count(), 1);
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| {
                    matches!(outcome, Err(BindingPublicationError::StalePublicationToken))
                })
                .count(),
            1
        );
        assert_eq!(table.snapshot().current_bindings, 1);
    });
}

#[test]
fn two_vm_shutdown_and_last_text_reclaim_are_isolated() {
    loom::model(|| {
        let store = Arc::new(store(7, 1));
        let text = published_text(&store, 7);
        let module = ModuleId::new(nonzero(7));
        let first = Arc::new(table(7));
        let second = Arc::new(table(8));
        let first_binding = publish(&first, text.clone(), module, 1);
        let second_binding = publish(&second, text, module, 1);
        let closing_first = Arc::clone(&first);
        let entering_second = Arc::clone(&second);
        let closing_binding = first_binding.clone();
        let close = thread::spawn(move || {
            closing_first.close_vm().expect("first close");
            assert!(
                closing_first
                    .retire_if_quiescent(&closing_binding)
                    .expect("first drains")
            );
            closing_first
                .reclaim(&closing_binding)
                .expect("first reclaims");
        });
        let enter = thread::spawn(move || {
            entering_second
                .enter_external(module)
                .expect("second VM remains current")
                .binding()
        });
        close.join().unwrap();
        assert_eq!(enter.join().unwrap(), second_binding);
        assert_eq!(store.snapshot().live_binding_leases, 1);
        store.close();
        second.close_vm().expect("second close");
        assert!(
            second
                .retire_if_quiescent(&second_binding)
                .expect("second drains")
        );
        second.reclaim(&second_binding).expect("second reclaims");
        assert_eq!(store.snapshot().lifecycle, TextStoreLifecycle::Closed);
    });
}
