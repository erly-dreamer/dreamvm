//! Atomic process recipient construction from retained OwnedTerm roles.

use core::convert::Infallible;

use dreamvm_gc::{
    ProcessHeap, ProcessOwnedTermCohortDetachCancellation, ProcessTermScope, Rootset,
};
use dreamvm_term::{
    AtomIndex, ExecutionWord, OwnedBinaryBytes, OwnedTerm, Pid, Port, PreparedTermBuildPlan, Ref,
    RegionSetFragmentInstallRejection, RegionSetNumber, RegionSetTermBuildRejection,
    SchedulerTermLease, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner, atom_registry,
};

fn with_detach_scope<R>(
    heap: &mut ProcessHeap,
    run: impl for<'scope> FnOnce(
        ProcessTermScope<'scope>,
        &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> R,
) -> R {
    let mut cancellation = None;
    let result = heap.with_term_scope(|scope| run(scope, &mut cancellation));
    if let Some(cancellation) = cancellation {
        assert!(cancellation.retire().is_ok());
    }
    result
}

fn install_binary_alias(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x5a; 65]))?;
        let aliases = builder.tuple(&[binary, binary])?;
        builder.select_result(aliases)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn install_existing_tuple(heap: &mut ProcessHeap, lease: &SchedulerTermLease) -> ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(29)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    output
}

fn exit_envelope_plan(role_count: usize, sender: Pid) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(role_count, |builder, roots| {
        let tag = builder.atom(atom_registry::intern("EXIT").atom().clone())?;
        let sender = builder.pid(sender)?;
        let mega = builder.unsigned_integer((1_u64 << 60) - 1)?;
        let seconds = builder.unsigned_integer(1_u64 << 60)?;
        let microseconds = builder.unsigned_integer(u64::MAX)?;
        let timestamp = builder.tuple(&[mega, seconds, microseconds])?;
        let mut fields = Vec::with_capacity(role_count + 3);
        fields.push(tag);
        fields.push(sender);
        fields.push(timestamp);
        for ordinal in 0..role_count {
            fields.push(builder.existing(roots.get(ordinal).unwrap())?);
        }
        let envelope = builder.tuple(&fields)?;
        builder.select_result(envelope)
    })
    .unwrap()
}

fn identity_envelope_plan(reference: Ref, port: Port) -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(1, |builder, roots| {
        let existing = builder.existing(roots.get(0).unwrap())?;
        let reference = builder.reference(reference)?;
        let port = builder.port(port)?;
        let result = builder.tuple(&[existing, reference, port])?;
        builder.select_result(result)
    })
    .unwrap()
}

#[test]
fn direct_identity_publication_and_foreign_rollback_preserve_all_vheap_policy() {
    let vm = VmIdentityDomain::new();
    let local_ref = vm.mint_ref_words(&[17, 19, 23, 29, 31]).unwrap();
    let local_port = vm.mint_port((1_u64 << 60) - 1).unwrap();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(70_000));
    let mut existing = install_existing_tuple(&mut heap, &lease);
    let before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    identity_envelope_plan(local_ref, local_port),
                    TermBuildRootMap::from_complete_inventory_ordinals(1, Box::new([0])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(existing)?;
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut existing);
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);
    let after = heap.observation();
    assert_eq!(after.bin_vheap, before.bin_vheap);
    assert_eq!(after.bin_old_vheap, before.bin_old_vheap);
    assert_eq!(after.bin_vheap_size, before.bin_vheap_size);
    assert_eq!(after.bin_old_vheap_size, before.bin_old_vheap_size);
    assert_eq!(after.min_bin_vheap_size, before.min_bin_vheap_size);

    let foreign = VmIdentityDomain::new();
    let foreign_ref = foreign.mint_ref_words(&[37]).unwrap();
    let foreign_port = foreign.mint_port(41).unwrap();
    let before_rejection = heap.observation();
    let rejection = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    identity_envelope_plan(foreign_ref, foreign_port),
                    TermBuildRootMap::from_complete_inventory_ordinals(2, Box::new([0])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(existing)?;
                        admission.admit(output)?;
                        let mut roots = Rootset::with_capacity(2);
                        roots.push(&mut existing);
                        roots.push(&mut output);
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap_err();
    assert_eq!(rejection, RegionSetTermBuildRejection::RefIdentity);
    assert_eq!(heap.observation(), before_rejection);
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(existing, output, |existing, output| {
                assert_eq!(existing.tuple_arity().unwrap(), Some(1));
                assert_eq!(output.tuple_arity().unwrap(), Some(3));
            })
            .unwrap();
    });
}

#[test]
fn owned_reason_roles_and_exit_envelope_commit_as_one_recipient_transaction() {
    let vm = VmIdentityDomain::new();
    let sender = vm.mint_pid(131, 17).unwrap();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();

    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let source_word = install_binary_alias(&mut source, &lease);
    let owned = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&lease, source_word, retirement)
    })
        .result
        .unwrap();

    let mut destination = ProcessHeap::new_in_term_domain(&lease).unwrap();
    destination.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));
    let mut existing = install_existing_tuple(&mut destination, &lease);
    let before = destination.observation();
    let plan = exit_envelope_plan(3, sender);
    let commit = destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_term_build(
                    &lease,
                    vec![
                        OwnedTerm::portable_atom(atom_registry::intern("normal").atom().clone()),
                        owned.clone(),
                        owned,
                    ],
                    plan,
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |admission| {
                        admission.admit(existing)?;
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut existing);
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap();
    let mut output = destination.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);

    let after = destination.observation();
    assert_eq!(after.bin_vheap, before.bin_vheap + 65 / 8);
    assert_eq!(after.bin_old_vheap, before.bin_old_vheap);
    assert_eq!(after.bin_vheap_size, before.bin_vheap_size);
    assert_eq!(after.bin_old_vheap_size, before.bin_old_vheap_size);
    assert_eq!(after.min_bin_vheap_size, before.min_bin_vheap_size);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(existing, output, |existing, envelope| {
                assert_eq!(existing.tuple_arity().unwrap(), Some(1));
                assert_eq!(envelope.tuple_arity().unwrap(), Some(6));
                envelope
                    .with_tuple_element(2, |timestamp| {
                        assert_eq!(timestamp.tuple_arity().unwrap(), Some(3));
                        for (index, expected) in [
                            RegionSetNumber::BigInt(((1_i64 << 60) - 1).into()),
                            RegionSetNumber::BigInt((1_u64 << 60).into()),
                            RegionSetNumber::BigInt(u64::MAX.into()),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            timestamp
                                .with_tuple_element(index, |value| {
                                    assert_eq!(value.as_number().unwrap(), Some(expected));
                                })
                                .unwrap()
                                .unwrap();
                        }
                    })
                    .unwrap()
                    .unwrap();
                envelope
                    .with_tuple_element(3, |reason| {
                        assert_eq!(reason.as_atom().unwrap().unwrap().as_str(), "normal");
                    })
                    .unwrap()
                    .unwrap();
                envelope
                    .with_tuple_element(4, |left| {
                        envelope
                            .with_tuple_element(5, |right| {
                                assert!(left.exact_equal(&right).unwrap());
                                left.with_tuple_element(0, |binary| {
                                    assert_eq!(
                                        binary.as_binary_bytes().unwrap(),
                                        Some(vec![0x5a; 65])
                                    );
                                })
                                .unwrap()
                                .unwrap();
                            })
                            .unwrap()
                            .unwrap();
                    })
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
    });
}

#[test]
fn foreign_owned_reason_rejects_with_roots_and_all_vheap_policy_unchanged() {
    let source_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_source_domain, source_lease) = source_runtime.claim_term_domain_owner().unwrap();
    let mut source = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
    let source_word = install_binary_alias(&mut source, &source_lease);
    let owned = with_detach_scope(&mut source, |mut scope, retirement| {
        scope.detach_owned_term(&source_lease, source_word, retirement)
    })
        .result
        .unwrap();

    let destination_vm = VmIdentityDomain::new();
    let sender = destination_vm.mint_pid(137, 19).unwrap();
    let destination_runtime = VmIdentityRuntimeOwner::new(destination_vm);
    let (_destination_domain, destination_lease) =
        destination_runtime.claim_term_domain_owner().unwrap();
    let mut destination = ProcessHeap::new_in_term_domain(&destination_lease).unwrap();
    destination.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(60_000));
    let mut existing = install_existing_tuple(&mut destination, &destination_lease);
    let before = destination.observation();
    let failure = destination
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_owned_term_term_build(
                    &destination_lease,
                    vec![owned],
                    exit_envelope_plan(1, sender),
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |admission| {
                        admission.admit(existing)?;
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut existing);
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap_err();
    assert_eq!(
        failure.rejection,
        RegionSetFragmentInstallRejection::SourceVmMismatch
    );
    assert_eq!(destination.observation(), before);
    destination.with_term_scope(|mut scope| {
        scope
            .with_term_ref(existing, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}
