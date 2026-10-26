#[cfg(feature = "fixation-exit-presence")]
use super::fixation::ResidentEtsFixationPreparationPhase;
use std::sync::Arc;

use dreamvm_term::{OwnedTerm, OwnedTermRolePath, Pid, VmIdentityDomain};
use erly_symbols::Atom;

use crate::{AccessMode, TableType, WriteConcurrency};

use super::*;

use super::handles::MAX_TID_SEQUENCE;
use super::receipts::ResidentEtsClearVersion;
use super::table::ResidentEtsTableStorage;

#[cfg(feature = "fixation-exit-presence")]
mod exit_presence_laws {
    use super::*;

    fn time() -> ResidentEtsFixationTime {
        ResidentEtsFixationTime {
            monotonic: 7,
            timestamp: [0; 3],
        }
    }

    fn fixture(count: usize) -> (ResidentEtsRegistry, Arc<ResidentEtsTable>, Vec<Pid>, Pid) {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let fixers = (0..count)
            .map(|index| vm.mint_pid(index as u32 + 2, 0).unwrap())
            .collect();
        let absent = vm.mint_pid(1000, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("exit_presence_law"),
            owner,
            ResidentEtsCreateOptions {
                named_table: true,
                ..Default::default()
            },
        )
        .unwrap();
        (registry, table, fixers, absent)
    }

    fn ready(registry: &ResidentEtsRegistry, receipt: &mut ResidentEtsPreparedFixation) {
        for _ in 0..4096 {
            if registry.advance_fixation(receipt, 1).unwrap() {
                return;
            }
        }
        panic!("bounded owning fixation law completes")
    }

    fn fix(registry: &ResidentEtsRegistry, table: &Arc<ResidentEtsTable>, caller: &Pid) {
        let mut receipt =
            registry.prepare_fixation(Arc::clone(table), caller.clone(), false, true, time());
        ready(registry, &mut receipt);
        let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
        drop(displaced);
        receipt.retire().unwrap();
    }

    fn exit_request(registry: &ResidentEtsRegistry, caller: &Pid) -> ResidentEtsPreparedFixation {
        let mut scan = registry.begin_fixation_exit(caller.clone()).unwrap();
        let ResidentEtsFixationExitStep::Request(receipt) =
            registry.advance_fixation_exit(&mut scan, 1).unwrap()
        else {
            panic!("one fixed table produces the original exit request")
        };
        scan.retire().unwrap();
        receipt
    }

    #[test]
    fn absent_probe_obeys_zero_and_single_step_budgets_without_replacement_owners() {
        let (registry, table, fixers, absent) = fixture(3);
        for pid in &fixers {
            fix(&registry, &table, pid);
        }
        let before = table.metadata.read().unwrap().fixation.revision;
        let mut receipt = exit_request(&registry, &absent);
        assert!(!registry.advance_fixation(&mut receipt, 0).unwrap());
        assert!(receipt.prepared.is_none());
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        for next in 0..3 {
            let prepared = receipt.prepared.as_ref().unwrap();
            assert_eq!(prepared.next, next);
            assert_eq!(prepared.processes.capacity(), 0);
            assert!(!registry.advance_fixation(&mut receipt, 0).unwrap());
            assert_eq!(receipt.prepared.as_ref().unwrap().next, next);
            assert_eq!(
                registry.advance_fixation(&mut receipt, 1).unwrap(),
                next == 2
            );
        }
        let prepared = receipt.prepared.as_ref().unwrap();
        assert!(prepared.ready && !prepared.changed);
        assert!(prepared.processes.is_empty());
        assert_eq!(prepared.processes.capacity(), 0);
        assert!(
            registry
                .commit_fixation(&mut receipt, time())
                .unwrap()
                .is_none()
        );
        let metadata = table.metadata.read().unwrap();
        assert_eq!(metadata.fixation.revision, before);
        assert_eq!(metadata.fixation.total, 3);
        assert_eq!(
            metadata
                .fixation
                .processes
                .iter()
                .map(|(pid, _)| pid)
                .collect::<Vec<_>>(),
            fixers.iter().collect::<Vec<_>>()
        );
        drop(metadata);
        receipt.retire().unwrap();
    }

    #[test]
    fn first_middle_last_members_preserve_nested_release_and_original_copy_order() {
        for member in 0..3 {
            let (registry, table, fixers, _) = fixture(3);
            for pid in &fixers {
                fix(&registry, &table, pid);
                fix(&registry, &table, pid);
            }
            let mut receipt = exit_request(&registry, &fixers[member]);
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            for _ in 0..=member {
                assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            }
            let prepared = receipt.prepared.as_ref().unwrap();
            assert!(matches!(
                prepared.phase,
                ResidentEtsFixationPreparationPhase::AdmitCopy
            ));
            assert_eq!(prepared.next, 0);
            assert_eq!(prepared.processes.capacity(), 0);
            assert_eq!(table.metadata.read().unwrap().fixation.total, 6);
            assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
            let prepared = receipt.prepared.as_ref().unwrap();
            assert!(matches!(
                prepared.phase,
                ResidentEtsFixationPreparationPhase::Copy
            ));
            assert!(prepared.processes.capacity() >= 3);
            ready(&registry, &mut receipt);
            let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
            assert!(
                displaced.is_none(),
                "other fixers keep the original hash mode"
            );
            let metadata = table.metadata.read().unwrap();
            assert_eq!(metadata.fixation.total, 4);
            assert_eq!(
                metadata.fixation.processes,
                fixers
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| *index != member)
                    .map(|(_, pid)| (pid.clone(), 2))
                    .collect::<Vec<_>>()
            );
            drop(metadata);
            assert_eq!(receipt.retired_processes.len(), 3);
            receipt.retire().unwrap();
        }
    }

    #[test]
    fn changed_probe_and_ready_absence_keep_original_stale_retry_authority() {
        let (registry, table, fixers, absent) = fixture(3);
        for pid in &fixers {
            fix(&registry, &table, pid);
        }
        let mut receipt = exit_request(&registry, &absent);
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        fix(&registry, &table, &fixers[0]);
        assert_eq!(
            registry.advance_fixation(&mut receipt, 1),
            Err(ResidentEtsFixationRejection::Stale)
        );
        let mut retry = receipt.retry_request();
        assert!(retry.prepared.is_none());
        receipt.retire().unwrap();
        ready(&registry, &mut retry);
        fix(&registry, &table, &fixers[1]);
        assert!(matches!(
            registry.commit_fixation(&mut retry, time()),
            Err(ResidentEtsFixationRejection::Stale)
        ));
        let mut retry_again = retry.retry_request();
        retry.retire().unwrap();
        ready(&registry, &mut retry_again);
        assert!(
            registry
                .commit_fixation(&mut retry_again, time())
                .unwrap()
                .is_none()
        );
        assert_eq!(table.metadata.read().unwrap().fixation.total, 5);
        retry_again.retire().unwrap();
    }

    #[test]
    fn member_admits_copy_before_original_copy_revision_refusal() {
        let (registry, table, fixers, _) = fixture(1);
        fix(&registry, &table, &fixers[0]);
        let mut receipt = exit_request(&registry, &fixers[0]);
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        fix(&registry, &table, &fixers[0]);
        assert!(!registry.advance_fixation(&mut receipt, 1).unwrap());
        assert!(receipt.prepared.as_ref().unwrap().processes.capacity() >= 1);
        assert_eq!(
            registry.advance_fixation(&mut receipt, 1),
            Err(ResidentEtsFixationRejection::Stale)
        );
        assert_eq!(table.metadata.read().unwrap().fixation.total, 2);
        receipt.retire().unwrap();
    }

    #[test]
    fn no_op_cannot_commit_to_deleted_or_same_name_replacement_table() {
        let (registry, table, fixers, absent) = fixture(1);
        fix(&registry, &table, &fixers[0]);
        let mut receipt = exit_request(&registry, &absent);
        ready(&registry, &mut receipt);
        remove_table(&registry, Arc::clone(&table)).unwrap();
        let replacement = create_table(
            &registry,
            table.name(),
            table.owner(),
            ResidentEtsCreateOptions {
                named_table: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_ne!(replacement.id(), table.id());
        assert!(matches!(
            registry.commit_fixation(&mut receipt, time()),
            Err(ResidentEtsFixationRejection::Badarg)
        ));
        assert_eq!(replacement.metadata.read().unwrap().fixation.total, 0);
        receipt.retire().unwrap();
        let foreign = VmIdentityDomain::new().mint_pid(9, 0).unwrap();
        assert!(matches!(
            registry.begin_fixation_exit(foreign),
            Err(ResidentEtsFixationRejection::Badarg)
        ));
    }

    #[test]
    fn final_nested_member_release_purges_real_deleted_hash_anchor() {
        let (registry, table, fixers, _) = fixture(1);
        let hash = table.hash().unwrap();
        let mutation = hash
            .snapshot()
            .query(0x71)
            .unwrap()
            .prepare_missing_insert(
                OwnedTerm::portable_small(7).unwrap(),
                vec![OwnedTerm::portable_small(71).unwrap()],
                0,
            )
            .unwrap_or_else(|_| panic!("real lower insertion prepares"));
        hash.commit(mutation)
            .unwrap_or_else(|_| panic!("real lower insertion commits"));
        for _ in 0..3 {
            fix(&registry, &table, &fixers[0]);
        }
        let mutation = hash
            .snapshot()
            .query(0x71)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
            .unwrap_or_else(|_| panic!("fixed removal prepares"));
        hash.commit(mutation)
            .unwrap_or_else(|_| panic!("fixed removal commits"));
        let old = hash.snapshot();
        assert!(old.fixed());
        assert_eq!(old.object_count(), 0);
        // Logical key counts exclude deleted seats; inspect the retained
        // physical bucket to prove this is an actual fixed anchor.
        assert_eq!(old.key_count(), 0);
        assert_eq!(old.statistics().kept_items, 1);
        let anchor = old.query(0x71).unwrap();
        assert_eq!(anchor.candidate_count(), 1);
        let candidate = anchor.candidate(0).unwrap().unwrap();
        assert_eq!(candidate.key.as_portable_small(), Some(7));
        assert_eq!(candidate.object_count, 0);
        let mut receipt = exit_request(&registry, &fixers[0]);
        ready(&registry, &mut receipt);
        let displaced = registry.commit_fixation(&mut receipt, time()).unwrap();
        assert!(displaced.is_some());
        assert_eq!(table.metadata.read().unwrap().fixation.total, 0);
        assert!(!hash.snapshot().fixed());
        assert_eq!(hash.snapshot().key_count(), 0);
        assert_eq!(hash.snapshot().statistics().kept_items, 0);
        assert_eq!(hash.snapshot().query(0x71).unwrap().candidate_count(), 0);
        assert_eq!(
            old.statistics().kept_items,
            1,
            "accepted original source survives publication"
        );
        assert_eq!(old.query(0x71).unwrap().candidate_count(), 1);
        assert_eq!(
            old.query(0x71)
                .unwrap()
                .candidate(0)
                .unwrap()
                .unwrap()
                .key
                .as_portable_small(),
            Some(7)
        );
        assert!(
            table.metadata.try_write().is_ok(),
            "postlease retirement holds no metadata guard"
        );
        drop(displaced);
        receipt.retire().unwrap();
        drop(old);
    }
}

#[test]
fn panic_snapshot_skips_ets_when_directory_writer_is_held() {
    let registry = ResidentEtsRegistry::new(VmIdentityDomain::new());
    let _writer = registry.tables.write().unwrap();
    assert!(matches!(
        registry.try_snapshot_host_table_infos(None),
        Err(ResidentEtsTryHostSnapshotFailure::Busy)
    ));
}

fn atom(name: &str) -> Atom {
    name.parse().unwrap()
}

fn create_table(
    registry: &ResidentEtsRegistry,
    name: Atom,
    owner: Pid,
    options: ResidentEtsCreateOptions,
) -> Result<Arc<ResidentEtsTable>, ResidentEtsCreateFailure> {
    let prepared = registry
        .prepare_create(ResidentEtsCreateRequest::new(name, owner, options))
        .map_err(|failure| failure.into_parts().1)?;
    registry
        .commit_create(prepared)
        .map_err(|failure| failure.into_parts().1)
}

fn remove_table(
    registry: &ResidentEtsRegistry,
    table: Arc<ResidentEtsTable>,
) -> Result<Arc<ResidentEtsTable>, ResidentEtsTableLookup> {
    let receipt = registry
        .prepare_delete(table)
        .map_err(|failure| failure.1)?;
    registry
        .commit_delete(receipt)
        .map_err(|failure| failure.into_parts().1)
}

#[test]
fn ac_tab_master_scan_keeps_compound_application_wildcard() {
    use dreamvm_term::{
        PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap,
        VmIdentityRuntimeOwner,
    };

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
    let atoms = dreamvm_atom_table::AtomTable::new(128);
    let master = vm.mint_pid(7, 0).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let tag = builder.atom(atom("application_master"))?;
        let app_tag = builder.atom(atom("compound_app"))?;
        let app_number = builder.small(17)?;
        let app = builder.tuple(&[app_tag, app_number])?;
        let key = builder.tuple(&[tag, app])?;
        let pid = builder.pid(master.clone())?;
        let row = builder.tuple(&[key, pid])?;
        builder.select_result(row)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |atom: Atom| atoms.intern(atom.as_str()),
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let row = heap
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let mut detach_retirement = None;
    let detached = heap.detach_term(&lease, row.exported_root, &mut detach_retirement);
    drop(heap);
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("ac_tab row detach cancellation retires after heap use");
    }
    let object = detached
        .result
        .expect("ac_tab row detaches")
        .into_owned()
        .expect("ac_tab row has selected owned publication");
    let key = object
        .clone()
        .select_same_backing_roles(Box::new([OwnedTermRolePath::root()
            .tuple_field(0)
            .unwrap()]))
        .unwrap()
        .into_roles()
        .pop()
        .unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("ac_tab"),
        master.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            access: AccessMode::Public,
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let route = table.hash().unwrap().snapshot().query(7).unwrap();
    let mutation = route
        .prepare_missing_insert(key, vec![object], 0)
        .unwrap_or_else(|_| panic!("the vacant hash route accepts the test row"));
    table
        .hash()
        .unwrap()
        .commit(mutation)
        .unwrap_or_else(|_| panic!("the prepared hash insertion commits"));

    let mut scan = registry
        .begin_ac_tab_application_masters(&master)
        .unwrap()
        .unwrap();
    let mut found = Vec::new();
    for _ in 0..16 {
        match scan.advance().unwrap() {
            ResidentAcTabApplicationMastersStep::Pending => {}
            ResidentAcTabApplicationMastersStep::Master(pid) => found.push(pid),
            ResidentAcTabApplicationMastersStep::End => break,
        }
    }
    assert_eq!(found, vec![master]);
    assert!(matches!(
        scan.advance(),
        Err(ResidentAcTabHostQueryRejection::Terminal)
    ));
}

#[test]
fn owner_exit_transfers_in_table_order_and_removes_unheired_tables() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let first = create_table(
        &registry,
        atom("first_transfer"),
        owner.clone(),
        ResidentEtsCreateOptions {
            heir: Some((
                heir.clone(),
                Some(OwnedTerm::portable_atom(atom("first_data"))),
            )),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let silent = create_table(
        &registry,
        atom("silent_transfer"),
        owner.clone(),
        ResidentEtsCreateOptions {
            heir: Some((heir.clone(), None)),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let named = create_table(
        &registry,
        atom("named_transfer"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            heir: Some((
                heir.clone(),
                Some(OwnedTerm::portable_atom(atom("named_data"))),
            )),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let removed = create_table(
        &registry,
        atom("removed_on_exit"),
        owner.clone(),
        ResidentEtsCreateOptions::default(),
    )
    .unwrap();
    let ResidentEtsPublicHandle::Anonymous(removed_tid) = removed.public_handle() else {
        panic!("an anonymous table must expose its magic-reference handle")
    };

    let (transfers, retired) = registry
        .handle_owner_exit(&owner, |candidate| candidate == &heir)
        .into_parts();
    assert_eq!(transfers.len(), 2);
    assert_eq!(retired.len(), 1);
    assert!(Arc::ptr_eq(&retired[0], &removed));
    assert_eq!(first.owner(), heir);
    assert_eq!(silent.owner(), heir);
    assert_eq!(named.owner(), heir);
    assert!(matches!(
        registry.resolve_tid(removed_tid.identity(), Some(&removed_tid.payload())),
        ResidentEtsTableLookup::Missing
    ));

    let mut transfers = transfers.into_iter();
    let (recipient, handle, previous_owner, data) = transfers
        .next()
        .expect("the first explicit transfer remains ordered")
        .into_parts();
    assert_eq!(recipient, heir);
    assert_eq!(previous_owner, owner);
    assert!(matches!(handle, ResidentEtsPublicHandle::Anonymous(tid) if tid.table() == first.id()));
    assert_eq!(data.as_portable_atom(), Some(&atom("first_data")));

    let (recipient, handle, previous_owner, data) = transfers
        .next()
        .expect("the named explicit transfer remains ordered")
        .into_parts();
    assert_eq!(recipient, heir);
    assert_eq!(previous_owner, owner);
    assert!(matches!(
        handle,
        ResidentEtsPublicHandle::Named(name) if name == atom("named_transfer")
    ));
    assert_eq!(data.as_portable_atom(), Some(&atom("named_data")));
    assert!(transfers.next().is_none());
}

#[test]
fn owner_exit_destroys_tables_whose_configured_heir_disappeared() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("dead_heir"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            heir: Some((
                heir,
                Some(OwnedTerm::portable_atom(atom("unpublished_data"))),
            )),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();

    let (transfers, retired) = registry.handle_owner_exit(&owner, |_| false).into_parts();
    assert!(transfers.is_empty());
    assert_eq!(retired.len(), 1);
    assert!(Arc::ptr_eq(&retired[0], &table));
    assert!(matches!(
        registry.resolve_name(&table.name()),
        ResidentEtsTableLookup::Missing
    ));
}

#[test]
fn whole_vm_shutdown_retires_heired_tables_without_transfer() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let named = create_table(
        &registry,
        atom("halt_named"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            heir: Some((
                heir.clone(),
                Some(OwnedTerm::portable_atom(atom("halt_data"))),
            )),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let anonymous = create_table(
        &registry,
        atom("halt_anonymous"),
        owner.clone(),
        ResidentEtsCreateOptions {
            heir: Some((heir, None)),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let ResidentEtsPublicHandle::Anonymous(anonymous_tid) = anonymous.public_handle() else {
        panic!("the shutdown fixture retains an anonymous ETS tid")
    };

    let mut retired = Vec::new();
    let incident = registry.shutdown_owner_without_heir(&owner, |table| retired.push(table));

    assert!(incident.is_none());
    assert_eq!(retired.len(), 2);
    assert!(retired.iter().all(|table| table.owner() == owner));
    assert_eq!(registry.table_count(), 0);
    assert!(matches!(
        registry.resolve_name(&named.name()),
        ResidentEtsTableLookup::Missing
    ));
    assert!(matches!(
        registry.resolve_tid(anonymous_tid.identity(), Some(&anonymous_tid.payload())),
        ResidentEtsTableLookup::Missing
    ));
}

#[test]
fn whole_vm_shutdown_releases_directory_locks_before_each_retirement() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let first = create_table(
        &registry,
        atom("halt_reentrant_first"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let second = create_table(
        &registry,
        atom("halt_reentrant_second"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();

    let mut calls = 0usize;
    let incident = registry.shutdown_owner_without_heir(&owner, |table| {
        calls += 1;
        assert!(registry.table_count() < 2);
        assert!(matches!(
            registry.resolve_name(&table.name()),
            ResidentEtsTableLookup::Missing
        ));
        if calls == 1 {
            panic!("injected reentrant shutdown retirement");
        }
        drop(table);
    });

    assert!(incident.is_some());
    assert_eq!(calls, 2);
    assert_eq!(registry.table_count(), 0);
    assert!(matches!(
        registry.resolve_name(&first.name()),
        ResidentEtsTableLookup::Missing
    ));
    assert!(matches!(
        registry.resolve_name(&second.name()),
        ResidentEtsTableLookup::Missing
    ));
}

#[test]
fn registry_keeps_vm_identity_and_distinguishes_stale_tid() {
    let vm = VmIdentityDomain::new();
    let other = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm.clone());
    let table = create_table(
        &registry,
        atom("selected_set"),
        owner,
        ResidentEtsCreateOptions::default(),
    )
    .unwrap();
    let ResidentEtsPublicHandle::Anonymous(tid) = table.public_handle() else {
        panic!("unnamed table must return a tid")
    };
    assert!(matches!(
        registry.resolve_tid(tid.identity(), Some(&tid.payload)),
        ResidentEtsTableLookup::Live(_)
    ));
    remove_table(&registry, Arc::clone(&table)).unwrap();
    assert_eq!(
        registry.classify_tid(tid.identity(), Some(&tid.payload)),
        ResidentEtsTidClass::Stale(table.id())
    );
    assert!(matches!(
        registry.resolve_tid(tid.identity(), Some(&tid.payload)),
        ResidentEtsTableLookup::Missing
    ));

    let foreign = other.mint_ref([1, 0, 0]).unwrap();
    assert_eq!(
        registry.classify_tid(&foreign, None),
        ResidentEtsTidClass::ForeignReference
    );
    assert!(matches!(
        registry.resolve_tid(&foreign, None),
        ResidentEtsTableLookup::Foreign
    ));
    let ordinary = vm.mint_ref([2, 0, 0]).unwrap();
    assert!(matches!(
        registry.resolve_tid(&ordinary, None),
        ResidentEtsTableLookup::InvalidReference
    ));
}

#[test]
fn named_publication_is_atomic_and_vm_qualified() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let foreign = VmIdentityDomain::new().mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let options = ResidentEtsCreateOptions {
        named_table: true,
        ..ResidentEtsCreateOptions::default()
    };
    let table = create_table(&registry, atom("named_selected"), owner, options).unwrap();
    assert!(matches!(
        registry.resolve_name(&table.name()),
        ResidentEtsTableLookup::Live(_)
    ));
    assert!(matches!(
        create_table(
            &registry,
            atom("foreign_selected"),
            foreign,
            ResidentEtsCreateOptions::default(),
        ),
        Err(ResidentEtsCreateFailure::ForeignVm)
    ));
    assert_eq!(registry.table_count(), 1);
}

#[test]
fn every_hash_table_type_selects_the_callback_free_owner() {
    for (ordinal, table_type) in [TableType::Set, TableType::Bag, TableType::DuplicateBag]
        .into_iter()
        .enumerate()
    {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom(&format!("hash_kind_{ordinal}")),
            owner,
            ResidentEtsCreateOptions {
                table_type,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        assert_eq!(table.table_type(), table_type);
        assert!(table.hash().is_some());
        assert_eq!(table.hash().unwrap().snapshot().object_count(), 0);
    }
}

#[test]
fn atomic_clear_retains_count_and_refuses_stale_versions() {
    for table_type in [TableType::Set, TableType::OrderedSet] {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("atomic_clear"),
            owner,
            ResidentEtsCreateOptions {
                table_type,
                ..ResidentEtsCreateOptions::default()
            },
        )
        .unwrap();
        let key = OwnedTerm::portable_small(1).unwrap();
        let object = OwnedTerm::portable_small(10).unwrap();
        if let Some(hash) = table.hash() {
            let mutation = hash
                .snapshot()
                .query(1)
                .unwrap()
                .prepare_missing_insert(key, vec![object], 0)
                .unwrap_or_else(|_| panic!("one absent key prepares"));
            hash.commit(mutation)
                .unwrap_or_else(|_| panic!("one object publishes"));
        } else {
            let ordered = table.ordered().unwrap();
            let mutation = ordered
                .snapshot()
                .query()
                .prepare_put(key, vec![object])
                .unwrap_or_else(|_| panic!("one absent ordered key prepares"));
            ordered
                .commit(mutation)
                .unwrap_or_else(|_| panic!("one ordered object publishes"));
        }
        let mut accepted = registry
            .prepare_clear(Arc::clone(&table))
            .unwrap_or_else(|_| panic!("the exact indexed table prepares"));
        let mut stale = registry
            .prepare_clear(Arc::clone(&table))
            .unwrap_or_else(|_| panic!("the same version prepares independently"));
        assert_eq!(accepted.object_count(), 1);
        assert_eq!(stale.object_count(), 1);
        assert!(Arc::ptr_eq(&accepted.table, &table));
        assert!(Arc::ptr_eq(&stale.table, &table));
        let table_id = table.id();
        let displaced = registry.commit_clear(&mut accepted).unwrap();
        assert_eq!(
            accepted.object_count(),
            1,
            "the source snapshot remains retained"
        );
        let generation = match (&table.storage, &displaced) {
            (ResidentEtsTableStorage::Hash(hash), ResidentEtsClearRetirement::Hash(old)) => {
                assert_eq!(old.object_count(), 1);
                assert_eq!(hash.snapshot().object_count(), 0);
                hash.snapshot().generation()
            }
            (
                ResidentEtsTableStorage::Ordered(ordered),
                ResidentEtsClearRetirement::Ordered(old),
            ) => {
                assert_eq!(old.object_count(), 1);
                assert_eq!(ordered.snapshot().object_count(), 0);
                ordered.snapshot().generation()
            }
            _ => panic!("clear preserves the selected backend"),
        };
        assert!(matches!(
            registry.commit_clear(&mut stale),
            Err(ResidentEtsClearRejection::StalePublication)
        ));
        assert_eq!(stale.object_count(), 1);
        match (&table.storage, &stale.version) {
            (
                ResidentEtsTableStorage::Hash(hash),
                ResidentEtsClearVersion::Hash { replacement, .. },
            ) => {
                assert!(
                    replacement.is_some(),
                    "refusal preserves the unpublished replacement"
                );
                assert_eq!(hash.snapshot().object_count(), 0);
                assert_eq!(hash.snapshot().generation(), generation);
            }
            (
                ResidentEtsTableStorage::Ordered(ordered),
                ResidentEtsClearVersion::Ordered { replacement, .. },
            ) => {
                assert!(
                    replacement.is_some(),
                    "refusal preserves the unpublished replacement"
                );
                assert_eq!(ordered.snapshot().object_count(), 0);
                assert_eq!(ordered.snapshot().generation(), generation);
            }
            _ => panic!("refusal preserves the selected backend"),
        }
        assert_eq!(table.id(), table_id);
        assert!(Arc::ptr_eq(
            registry.tables().get(&table_id).unwrap(),
            &table
        ));
        drop((displaced, accepted, stale));
    }
}

#[test]
fn ordered_slots_preserve_terminal_coordinates_and_multiobject_lower_versions() {
    use dreamvm_term::ResidentEtsHashSlotStep as Step;
    for copies in [1, 2] {
        let vm = VmIdentityDomain::new();
        let owner = vm.mint_pid(1, 0).unwrap();
        let registry = ResidentEtsRegistry::new(vm);
        let table = create_table(
            &registry,
            atom("slot_rank_lower_source"),
            owner,
            ResidentEtsCreateOptions {
                table_type: TableType::OrderedSet,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            matches!(table.begin_slot(0), Ok(None)),
            "empty terminal remains exact"
        );
        let ordered = table.ordered().unwrap();
        let objects = (0..copies)
            .map(|index| OwnedTerm::portable_small(10 + index as i64).unwrap())
            .collect();
        let mutation = ordered
            .snapshot()
            .query()
            .prepare_put(OwnedTerm::portable_small(1).unwrap(), objects)
            .unwrap_or_else(|_| panic!("nonempty lower object vector prepares"));
        ordered
            .commit(mutation)
            .unwrap_or_else(|_| panic!("lower version publishes"));
        assert_eq!(ordered.snapshot().key_count(), 1);
        assert_eq!(ordered.snapshot().object_count(), copies);
        for slot in 0..copies {
            let mut cursor = table.begin_slot(slot).unwrap().unwrap();
            #[cfg(feature = "ordered-slot-rank")]
            assert_eq!(
                matches!(&cursor, ResidentEtsSlotCursor::OrderedRank(_)),
                copies == 1
            );
            assert!(matches!(cursor.advance(0), Ok(Step::Pending { work: 0 })));
            let mut object = None;
            for _ in 0..4 {
                match cursor
                    .advance(1)
                    .unwrap_or_else(|_| panic!("unchanged lower slot advances"))
                {
                    Step::Pending { work: 1 } => {}
                    Step::Object {
                        object: found,
                        work: 1,
                    } => {
                        object = Some(found);
                        break;
                    }
                    _ => panic!("exact lower slot object"),
                }
            }
            assert_eq!(object.unwrap().as_portable_small(), Some(10 + slot as i64));
            assert!(matches!(cursor.advance(0), Ok(Step::End { work: 0 })));
        }
        assert!(matches!(table.begin_slot(copies), Ok(None)));
        assert!(matches!(
            table.begin_slot(copies + 1),
            Err(ResidentEtsRawKeyRejection::Projection)
        ));
    }
}

#[test]
fn ordered_table_type_selects_the_arithmetic_route_owner() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("selected_ordered"),
        owner,
        ResidentEtsCreateOptions {
            table_type: TableType::OrderedSet,
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    assert!(table.hash().is_none());
    assert_eq!(table.ordered().unwrap().snapshot().key_count(), 0);
}

#[test]
fn create_refusals_return_the_exact_unpublished_owner() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let foreign_owner = VmIdentityDomain::new().mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);

    let foreign = ResidentEtsCreateRequest::new(
        atom("foreign_owner"),
        foreign_owner.clone(),
        ResidentEtsCreateOptions::default(),
    );
    let failure = registry
        .prepare_create(foreign)
        .err()
        .expect("a foreign owner must be rejected before publication");
    let (request, reason) = failure.into_parts();
    let (name, recovered_owner, options) = request.into_parts();
    assert_eq!(reason, ResidentEtsCreateFailure::ForeignVm);
    assert_eq!(name, atom("foreign_owner"));
    assert_eq!(recovered_owner, foreign_owner);
    assert_eq!(options.table_type, TableType::Set);
    assert_eq!(registry.table_count(), 0);

    let first = match registry.prepare_create(ResidentEtsCreateRequest::new(
        atom("duplicate_name"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        },
    )) {
        Ok(prepared) => prepared,
        Err(_) => panic!("the first named draft must prepare"),
    };
    let second = match registry.prepare_create(ResidentEtsCreateRequest::new(
        atom("duplicate_name"),
        owner,
        ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        },
    )) {
        Ok(prepared) => prepared,
        Err(_) => panic!("the competing named draft must prepare before publication"),
    };
    assert!(registry.commit_create(first).is_ok());
    let failure = registry
        .commit_create(second)
        .err()
        .expect("the exact unpublished duplicate must be returned");
    let (prepared, reason) = failure.into_parts();
    assert_eq!(reason, ResidentEtsCreateFailure::NameExists);
    assert!(matches!(
        prepared.public_handle(),
        ResidentEtsPublicHandle::Named(name) if name == atom("duplicate_name")
    ));
    assert_eq!(registry.table_count(), 1);
}

#[test]
fn create_system_limit_and_stale_delete_preserve_exact_receipts() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    *registry
        .next_id
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = MAX_TID_SEQUENCE + 1;
    let request = ResidentEtsCreateRequest::new(
        atom("exhausted"),
        owner.clone(),
        ResidentEtsCreateOptions::default(),
    );
    let failure = registry
        .prepare_create(request)
        .err()
        .expect("an exhausted tid sequence must reject without publication");
    let (request, reason) = failure.into_parts();
    assert_eq!(reason, ResidentEtsCreateFailure::SystemLimit);
    let (name, recovered_owner, _) = request.into_parts();
    assert_eq!(name, atom("exhausted"));
    assert_eq!(recovered_owner, owner);
    assert_eq!(registry.table_count(), 0);

    *registry
        .next_id
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = 1;
    let table = create_table(
        &registry,
        atom("delete_receipt"),
        owner,
        ResidentEtsCreateOptions::default(),
    )
    .unwrap();
    let first = match registry.prepare_delete(Arc::clone(&table)) {
        Ok(receipt) => receipt,
        Err(_) => panic!("the live table must yield its first delete receipt"),
    };
    let stale = match registry.prepare_delete(Arc::clone(&table)) {
        Ok(receipt) => receipt,
        Err(_) => panic!("the live table must yield a competing delete receipt"),
    };
    assert!(registry.commit_delete(first).is_ok());
    let failure = registry
        .commit_delete(stale)
        .err()
        .expect("a consumed table publication must reject the stale receipt");
    let (receipt, reason) = failure.into_parts();
    assert!(Arc::ptr_eq(receipt.table(), &table));
    assert!(matches!(reason, ResidentEtsTableLookup::Missing));
}

#[test]
fn heir_data_moves_only_with_the_unpublished_table_owner() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let data = OwnedTerm::portable_small(37).unwrap();
    let prepared = match registry.prepare_create(ResidentEtsCreateRequest::new(
        atom("heir_data"),
        owner,
        ResidentEtsCreateOptions {
            heir: Some((heir.clone(), Some(data))),
            ..ResidentEtsCreateOptions::default()
        },
    )) {
        Ok(prepared) => prepared,
        Err(_) => panic!("a local heir draft must prepare"),
    };
    assert_eq!(registry.table_count(), 0);
    let table = match registry.commit_create(prepared) {
        Ok(table) => table,
        Err(_) => panic!("the local heir draft must publish"),
    };
    let (stored_heir, stored_data) = table.heir().expect("heir metadata remains owned");
    assert_eq!(stored_heir, heir);
    assert!(stored_data.is_some());
}

#[test]
fn all_snapshot_freezes_named_and_anonymous_handles_in_creation_order() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let anonymous = create_table(
        &registry,
        atom("anonymous_metadata"),
        owner.clone(),
        ResidentEtsCreateOptions::default(),
    )
    .unwrap();
    let named = create_table(
        &registry,
        atom("named_handle"),
        owner,
        ResidentEtsCreateOptions {
            named_table: true,
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let frozen = registry.snapshot_all().unwrap();
    let mut exit_scan = registry.begin_fixation_exit(anonymous.owner()).unwrap();
    let admitted_ids = [anonymous.id(), named.id()];
    assert_eq!(&*exit_scan.snapshot, &admitted_ids);
    assert_eq!(frozen.generation(), 2);
    assert_eq!(frozen.len(), 2);
    assert!(matches!(
        frozen.handle(0),
        Some(ResidentEtsPublicHandle::Anonymous(tid)) if tid.table() == anonymous.id()
    ));
    assert!(matches!(
        frozen.handle(1),
        Some(ResidentEtsPublicHandle::Named(name)) if *name == named.name()
    ));

    remove_table(&registry, named).unwrap();
    assert_eq!(registry.snapshot_all().unwrap().generation(), 3);
    assert_eq!(
        frozen.len(),
        2,
        "a frozen all/0 cohort is not replayed after directory mutation"
    );
    let replacement = create_table(
        &registry,
        atom("named_handle"),
        anonymous.owner(),
        ResidentEtsCreateOptions {
            named_table: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        !exit_scan.snapshot.contains(&replacement.id()),
        "a reused public name cannot replace an admitted internal identity"
    );
    assert_eq!(&*exit_scan.snapshot, &admitted_ids);
    assert!(matches!(
        registry.advance_fixation_exit(&mut exit_scan, 64),
        Ok(ResidentEtsFixationExitStep::Complete)
    ));
    assert_eq!(exit_scan.next, admitted_ids.len());
    exit_scan.retire().unwrap();
}

#[test]
fn info_snapshot_preserves_exact_metadata_and_scalar_shapes() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("info_metadata"),
        owner.clone(),
        ResidentEtsCreateOptions {
            table_type: TableType::Bag,
            access: AccessMode::Public,
            named_table: true,
            keypos: 2,
            read_concurrency: true,
            write_concurrency: WriteConcurrency::Auto,
            compressed: true,
            decentralized_counters: true,
            heir: Some((heir.clone(), None)),
        },
    )
    .unwrap();

    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Name).value,
        Some(ResidentEtsInfoValue::Atom(name)) if name == atom("info_metadata")
    ));
    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Owner).value,
        Some(ResidentEtsInfoValue::Pid(observed)) if observed == owner
    ));
    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Heir).value,
        Some(ResidentEtsInfoValue::Pid(observed)) if observed == heir
    ));
    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Id).value,
        Some(ResidentEtsInfoValue::Tid(tid)) if tid.table() == table.id()
    ));
    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Size).value,
        Some(ResidentEtsInfoValue::Unsigned(0))
    ));
    assert!(matches!(
        table.snapshot_info(ResidentEtsInfoItem::Fixed).value,
        Some(ResidentEtsInfoValue::Boolean(false))
    ));
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
            .value,
        Some(ResidentEtsInfoValue::WriteConcurrency(
            WriteConcurrency::Auto
        ))
    ));
    assert_eq!(
        ResidentEtsInfoItem::from_name("safe_fixed_monotonic_time"),
        Some(ResidentEtsInfoItem::SafeFixedMonotonicTime)
    );
    assert_eq!(ResidentEtsInfoItem::from_name("no_such_item"), None);
}

#[test]
fn binary_info_does_not_drain_deleted_fixed_anchors_in_one_step() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("ac_tab"),
        owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            ..Default::default()
        },
    )
    .unwrap();
    let hash = table.hash().unwrap();
    for key in 0..32 {
        let mutation = hash
            .snapshot()
            .query(key as u64)
            .unwrap()
            .prepare_missing_insert(
                OwnedTerm::portable_small(key).unwrap(),
                vec![OwnedTerm::portable_small(key).unwrap()],
                0,
            )
            .unwrap_or_else(|_| panic!("original table insertion prepares"));
        hash.commit(mutation)
            .unwrap_or_else(|_| panic!("original table insertion publishes"));
    }
    let time = ResidentEtsFixationTime {
        monotonic: 7,
        timestamp: [0; 3],
    };
    let mut fixation = registry.prepare_fixation(Arc::clone(&table), owner, false, true, time);
    let mut ready = false;
    for _ in 0..64 {
        if registry.advance_fixation(&mut fixation, 1).unwrap() {
            ready = true;
            break;
        }
    }
    assert!(ready, "original fixation admission completes");
    drop(registry.commit_fixation(&mut fixation, time).unwrap());
    fixation.retire().unwrap();
    for key in 0..32 {
        let mutation = hash
            .snapshot()
            .query(key)
            .unwrap()
            .select(0)
            .unwrap()
            .prepare_remove()
            .unwrap_or_else(|_| panic!("fixed deletion prepares"));
        hash.commit(mutation)
            .unwrap_or_else(|_| panic!("fixed deletion publishes"));
    }
    assert_eq!(hash.snapshot().object_count(), 0);
    assert_eq!(hash.snapshot().statistics().kept_items, 32);
    let mut cursor = table.begin_binary_info().unwrap();
    assert!(
        matches!(
            cursor.advance().unwrap(),
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 1
            }
        ),
        "an empty logical table still has physical anchors to visit in later slices"
    );
    let mut scan_work = 1;
    loop {
        match cursor.advance().unwrap() {
            ResidentEtsBinaryInfoProgress::Pending {
                work_charged: 0,
                scan_work: 1,
            } => scan_work += 1,
            ResidentEtsBinaryInfoProgress::End { scan_work: 1 } => {
                scan_work += 1;
                break;
            }
            _ => panic!("deleted anchors have physical work and no semantic events"),
        }
    }
    assert_eq!(scan_work, 33, "all anchors and final End are charged");
    let mut missing = registry
        .begin_ac_tab_host_query(
            &table.owner(),
            ResidentAcTabHostKey::Environment {
                application: atom("sparse_scan_app"),
                key: atom("missing"),
            },
        )
        .unwrap()
        .unwrap();
    let mut masters = registry
        .begin_ac_tab_application_masters(&table.owner())
        .unwrap()
        .unwrap();
    for _ in 0..32 {
        assert!(matches!(
            missing.advance().unwrap(),
            ResidentAcTabHostQueryStep::Pending
        ));
        assert!(matches!(
            masters.advance().unwrap(),
            ResidentAcTabApplicationMastersStep::Pending
        ));
    }
    assert!(matches!(
        missing.advance().unwrap(),
        ResidentAcTabHostQueryStep::Missing
    ));
    assert!(matches!(
        masters.advance().unwrap(),
        ResidentAcTabApplicationMastersStep::End
    ));
}

#[test]
fn endpoint_lookup_retains_key_and_objects_across_table_clear() {
    use dreamvm_term::{
        PreparedTermBuildPlan, RegionSetFragmentInstallVHeapBase, RegionSetOwner, TermBuildRootMap,
        VmIdentityRuntimeOwner,
    };

    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = RegionSetOwner::new_empty(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let key = builder.small(7)?;
        let value = builder.small(71)?;
        let row = builder.tuple(&[key, value])?;
        builder.select_result(row)
    })
    .unwrap()
    .prepare_same_vm_process_term_build(
        |_atom: Atom| -> Result<dreamvm_term::AtomIndex, ()> { unreachable!() },
        TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
    )
    .unwrap();
    let row = heap
        .install_prepared_term_build(
            &lease,
            Box::new([]),
            RegionSetFragmentInstallVHeapBase::default(),
            plan,
        )
        .unwrap();
    let mut detach_retirement = None;
    let detached = heap.detach_term(&lease, row.exported_root, &mut detach_retirement);
    drop(heap);
    if let Some(cancellation) = detach_retirement {
        cancellation
            .retire()
            .expect("endpoint row detach cancellation retires after heap use");
    }
    let object = detached
        .result
        .expect("endpoint row detaches")
        .into_owned()
        .expect("endpoint row has selected owned publication");
    for table_type in [TableType::Set, TableType::OrderedSet] {
        for reverse in [false, true] {
            let registry = ResidentEtsRegistry::new(vm.clone());
            let table = create_table(
                &registry,
                atom("endpoint_snapshot"),
                vm.mint_pid(1, 0).unwrap(),
                ResidentEtsCreateOptions {
                    table_type,
                    ..ResidentEtsCreateOptions::default()
                },
            )
            .unwrap();
            let key = OwnedTerm::portable_small(7).unwrap();
            if let Some(hash) = table.hash() {
                let mutation = hash
                    .snapshot()
                    .query(7)
                    .unwrap()
                    .prepare_missing_insert(key, vec![object.clone()], 0)
                    .unwrap_or_else(|_| panic!("empty hash table admits the original row"));
                hash.commit(mutation)
                    .unwrap_or_else(|_| panic!("original row publishes"));
            } else {
                let ordered = table.ordered().unwrap();
                let mutation = ordered
                    .snapshot()
                    .query()
                    .prepare_put(key, vec![object.clone()])
                    .unwrap_or_else(|_| panic!("empty ordered table admits the original row"));
                ordered
                    .commit(mutation)
                    .unwrap_or_else(|_| panic!("original row publishes"));
            }
            let mut frozen = table.begin_raw_keys(reverse).unwrap();
            let (key, live) = frozen.next_with_liveness().unwrap().unwrap();
            assert!(live);
            assert_eq!(key.as_portable_small(), Some(7));
            let mut clear = registry
                .prepare_clear(Arc::clone(&table))
                .unwrap_or_else(|_| panic!("current table admits clear"));
            let displaced = registry.commit_clear(&mut clear).unwrap();
            assert!(
                table
                    .begin_raw_keys(reverse)
                    .unwrap()
                    .next_with_liveness()
                    .unwrap()
                    .is_none()
            );

            let (selected, mut objects) = frozen.selected_lookup().unwrap();
            assert_eq!(selected.as_portable_small(), Some(7));
            assert_eq!(objects.len(), 1);
            let original = objects.next().unwrap().unwrap();
            let values = original
                .select_same_backing_roles(Box::new([
                    OwnedTermRolePath::root().tuple_field(0).unwrap(),
                    OwnedTermRolePath::root().tuple_field(1).unwrap(),
                ]))
                .unwrap()
                .into_roles();
            assert_eq!(
                values
                    .iter()
                    .map(OwnedTerm::as_portable_small)
                    .collect::<Vec<_>>(),
                [Some(7), Some(71)]
            );
            assert!(objects.next().unwrap().is_none());
            drop((displaced, clear, frozen));
        }
    }
}

#[test]
fn binary_info_cursor_is_version_bound_and_work_bounded() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("binary_cursor"),
        owner,
        ResidentEtsCreateOptions::default(),
    )
    .unwrap();

    let mut empty = table.begin_binary_info().unwrap();
    assert_eq!(
        empty.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::End { scan_work: 1 }
    );

    let key = OwnedTerm::portable_small(7).unwrap();
    let object = OwnedTerm::portable_small(71).unwrap();
    let route = table.hash().unwrap().snapshot().query(0x71).unwrap();
    let mutation = route
        .prepare_missing_insert(key, vec![object], 0)
        .unwrap_or_else(|_| panic!("one absent small key must prepare"));
    table
        .hash()
        .unwrap()
        .commit(mutation)
        .unwrap_or_else(|_| panic!("one absent small key must publish"));

    let mut frozen = table.begin_binary_info().unwrap();
    assert_eq!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 0,
            scan_work: 1
        }
    );
    assert_eq!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 0,
            scan_work: 1
        }
    );
    assert!(matches!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 0,
            scan_work: 0
        }
    ));
    let next = table.hash().unwrap().snapshot().query(0x72).unwrap();
    let mutation = next
        .prepare_missing_insert(
            OwnedTerm::portable_small(8).unwrap(),
            vec![OwnedTerm::portable_small(81).unwrap()],
            0,
        )
        .unwrap_or_else(|_| panic!("the second absent small key must prepare"));
    table
        .hash()
        .unwrap()
        .commit(mutation)
        .unwrap_or_else(|_| panic!("the second absent small key must publish"));
    assert!(matches!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 1,
            scan_work: 0
        }
    ));
    assert_eq!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 0,
            scan_work: 1
        }
    );
    assert_eq!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::End { scan_work: 1 },
        "a frozen cursor never admits an object from a newer publication"
    );
    assert_eq!(
        frozen.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::End { scan_work: 1 },
        "a completed cursor never recaptures a newer table publication"
    );

    let selected = table
        .hash()
        .unwrap()
        .snapshot()
        .query(0x71)
        .unwrap()
        .select(0)
        .unwrap();
    let mut keyed = ResidentEtsBinaryInfoCursor::from_hash_key(selected.objects().unwrap());
    assert!(matches!(
        keyed.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 0,
            scan_work: 0
        }
    ));
    assert!(matches!(
        keyed.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::Pending {
            work_charged: 1,
            scan_work: 0
        }
    ));
    assert_eq!(
        keyed.advance().unwrap(),
        ResidentEtsBinaryInfoProgress::End { scan_work: 0 },
        "a keyed cursor does not enter a second table key"
    );
}

#[test]
fn owner_exit_never_hands_an_inherited_table_back_to_its_exiting_owner() {
    let vm = VmIdentityDomain::new();
    let first_owner = vm.mint_pid(1, 0).unwrap();
    let heir = vm.mint_pid(2, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);
    let table = create_table(
        &registry,
        atom("inherited"),
        first_owner.clone(),
        ResidentEtsCreateOptions {
            named_table: true,
            heir: Some((heir.clone(), Some(OwnedTerm::portable_atom(atom("data"))))),
            ..ResidentEtsCreateOptions::default()
        },
    )
    .unwrap();
    let (transfers, _) = registry
        .handle_owner_exit(&first_owner, |candidate| candidate == &heir)
        .into_parts();
    assert_eq!(transfers.len(), 1);
    assert_eq!(table.owner(), heir);

    // The heir is now owner and heir at once. A liveness callback that still
    // reports the exiting pid as live must not resurrect the table for it.
    let (transfers, retired) = registry.handle_owner_exit(&heir, |_| true).into_parts();
    assert!(transfers.is_empty());
    assert_eq!(retired.len(), 1);
    assert!(matches!(
        registry.resolve_name(&table.name()),
        ResidentEtsTableLookup::Missing
    ));
}

#[test]
fn concurrency_options_freeze_at_creation_and_persist_across_setopts() {
    let vm = VmIdentityDomain::new();
    let owner = vm.mint_pid(1, 0).unwrap();
    let registry = ResidentEtsRegistry::new(vm);

    // 1. Table created with public, write_concurrency=true, read_concurrency=true, decentralized_counters=true.
    let table = create_table(
        &registry,
        atom("pub_wc_rc"),
        owner.clone(),
        ResidentEtsCreateOptions {
            table_type: TableType::Set,
            access: AccessMode::Public,
            named_table: true,
            write_concurrency: WriteConcurrency::On,
            read_concurrency: true,
            decentralized_counters: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
            .value,
        Some(ResidentEtsInfoValue::WriteConcurrency(WriteConcurrency::On))
    ));
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::ReadConcurrency)
            .value,
        Some(ResidentEtsInfoValue::Boolean(true))
    ));
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::DecentralizedCounters)
            .value,
        Some(ResidentEtsInfoValue::Boolean(true))
    ));

    // Mutate protection to private via setopts: concurrency answers remain frozen as creation answers.
    let mut receipt = registry.prepare_setopts(
        Arc::clone(&table),
        Some(atom("pub_wc_rc")),
        owner.clone(),
        ResidentEtsSetOptions {
            protection: Some(AccessMode::Private),
            heir: None,
        },
    );
    registry.commit_setopts(&mut receipt, false).unwrap();

    assert_eq!(table.access(), AccessMode::Private);
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
            .value,
        Some(ResidentEtsInfoValue::WriteConcurrency(WriteConcurrency::On))
    ));
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::ReadConcurrency)
            .value,
        Some(ResidentEtsInfoValue::Boolean(true))
    ));
    assert!(matches!(
        table
            .snapshot_info(ResidentEtsInfoItem::DecentralizedCounters)
            .value,
        Some(ResidentEtsInfoValue::Boolean(true))
    ));

    // 2. Table created with private, write_concurrency=true, read_concurrency=true, decentralized_counters=true.
    // At creation, private protection disables fine locking, so effective wc/rc/dc are frozen as Off/false/false.
    let priv_table = create_table(
        &registry,
        atom("priv_wc_rc"),
        owner.clone(),
        ResidentEtsCreateOptions {
            table_type: TableType::Set,
            access: AccessMode::Private,
            named_table: true,
            write_concurrency: WriteConcurrency::On,
            read_concurrency: true,
            decentralized_counters: true,
            ..Default::default()
        },
    )
    .unwrap();

    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
            .value,
        Some(ResidentEtsInfoValue::WriteConcurrency(
            WriteConcurrency::Off
        ))
    ));
    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::ReadConcurrency)
            .value,
        Some(ResidentEtsInfoValue::Boolean(false))
    ));
    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::DecentralizedCounters)
            .value,
        Some(ResidentEtsInfoValue::Boolean(false))
    ));

    // Mutate private table to public via setopts: frozen flags remain Off/false/false.
    let mut receipt2 = registry.prepare_setopts(
        Arc::clone(&priv_table),
        Some(atom("priv_wc_rc")),
        owner,
        ResidentEtsSetOptions {
            protection: Some(AccessMode::Public),
            heir: None,
        },
    );
    registry.commit_setopts(&mut receipt2, false).unwrap();

    assert_eq!(priv_table.access(), AccessMode::Public);
    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::WriteConcurrency)
            .value,
        Some(ResidentEtsInfoValue::WriteConcurrency(
            WriteConcurrency::Off
        ))
    ));
    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::ReadConcurrency)
            .value,
        Some(ResidentEtsInfoValue::Boolean(false))
    ));
    assert!(matches!(
        priv_table
            .snapshot_info(ResidentEtsInfoItem::DecentralizedCounters)
            .value,
        Some(ResidentEtsInfoValue::Boolean(false))
    ));
}
