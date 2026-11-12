use core::convert::Infallible;

use dreamvm_term::{
    PreparedTermBuildCohortPlan, PreparedTermBuildPlan, TermDomainOwner, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};

use super::*;

fn lease() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (owner, lease) = runtime
        .claim_term_domain_owner()
        .expect("one test runtime claims its term domain");
    (runtime, owner, lease)
}

#[test]
fn owned_import_build_exposes_ordered_cohort_to_process_scope() {
    let (_runtime, _owner, lease) = lease();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildCohortPlan::build(0, |builder, _| {
        let value = builder.small(23)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_cohort_results(&[tuple, value, tuple])
    })
    .unwrap()
    .into_transaction_plan();
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_same_vm_owned_term_term_build(
                &lease,
                Vec::new(),
                plan,
                |_| -> Result<AtomIndex, Infallible> { unreachable!("no atoms") },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .install()
            .unwrap();
        let (built, _, _, incident) = commit.into_parts();
        assert!(!incident);
        assert_eq!(built.cohort_len(), Some(3));
        let mut values = built.into_cohort().unwrap().into_values();
        let mut tuple = scope.nil();
        let mut number = scope.nil();
        let mut alias = scope.nil();
        values.next().unwrap().publish_into(&mut tuple);
        values.next().unwrap().publish_into(&mut number);
        values.next().unwrap().publish_into(&mut alias);
        assert!(values.next().is_none());
        assert_eq!(tuple, alias);
        let mut field = scope.nil();
        assert!(
            scope
                .project_tuple_element_into(tuple, 0, &mut field)
                .unwrap()
        );
        assert_eq!(field, number);
    });
}

#[test]
fn foreign_owned_role_is_terminal_instead_of_retry() {
    let (_source_runtime, _source_owner, source_lease) = lease();
    let source_plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(42)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let (source, _) = ProcessHeap::build_off_vm_owned_plan(&source_lease, source_plan, |atom| {
        Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom))
    })
    .unwrap();
    let (_runtime, _owner, destination_lease) = lease();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(value)
    })
    .unwrap();
    let failure = ProcessHeap::build_off_vm_owned_plan_recoverable(
        &destination_lease,
        vec![source],
        plan,
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
    )
    .expect_err("foreign provenance cannot change on retry");
    assert!(matches!(
        failure,
        OffVmRecoverableOwnedTermBuildFailure::Fatal {
            retirement_incident: false,
        }
    ));
}

#[test]
fn zero_root_plan_publishes_only_canonical_owned_value() {
    let (_runtime, _owner, lease) = lease();
    let expected = dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok")
        .atom()
        .clone();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let result = builder.atom(expected.clone())?;
        builder.select_result(result)
    })
    .expect("the zero-root atom plan is bounded");

    let (owned, retirement_incident) =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_| -> Result<_, Infallible> {
            Ok(dreamvm_term::atom_registry::intern("off_vm_owned_plan_ok"))
        })
        .expect("the private empty owner builds and publishes once");

    assert_eq!(owned.as_portable_atom(), Some(&expected));
    assert!(!retirement_incident);
}

#[test]
fn local_root_plan_rejects_before_owner_commit() {
    let (_runtime, _owner, lease) = lease();
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let result = builder.existing(
            roots
                .get(0)
                .expect("the lexical plan owns its one local role"),
        )?;
        builder.select_result(result)
    })
    .expect("the lexical rooted plan is valid before destination admission");

    let failure =
        ProcessHeap::build_off_vm_owned_plan(&lease, plan, |_atom| -> Result<_, Infallible> {
            unreachable!("the rooted rejection resolves no atoms")
        })
        .expect_err("an off-VM transaction cannot admit a local owner role");

    assert!(matches!(
        failure,
        OffVmOwnedTermBuildFailure::Preparation(ProcessRegionTermBuildPreparationFailure::Plan(_))
    ));
    assert!(!failure.is_postcommit());
}

#[test]
fn detached_reply_keeps_source_publication_counters_and_pinned_aliases() {
    let (_runtime, _owner, lease) = lease();
    let mut source = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut original = source.with_term_scope(|scope| scope.nil());
    let seed = PreparedTermBuildPlan::build(0, |builder, _| {
        let number = builder.small(42)?;
        let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![7; 1024]))?;
        let value = builder.tuple(&[number, bytes])?;
        builder.select_result(value)
    })
    .unwrap();
    source.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                seed,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut original);
    });
    let before = source.observation();
    let before_words = source.region_set.heap_word_observation();
    let before_identity = source.region_set.root_scan_identity(&lease).unwrap();
    let before_allocated = source.committed_allocation_words();
    let reply_plan = || {
        PreparedTermBuildPlan::build(2, |builder, roots| {
            let first = builder.existing(roots.get(0).unwrap())?;
            let second = builder.existing(roots.get(1).unwrap())?;
            let reply = builder.tuple(&[first, second])?;
            builder.select_result(reply)
        })
        .unwrap()
    };
    let capture = |heap: &mut ProcessHeap| {
        heap.with_term_scope(|mut scope| {
            scope
                .with_term_ref(original, |value| value.pin())
                .unwrap()
                .unwrap()
        })
    };
    let pins = vec![capture(&mut source), capture(&mut source)];
    let mut retirement = None;
    let reply = source.with_term_scope(|mut scope| {
        scope.build_detached_reply_with_pins(
            &lease,
            reply_plan(),
            pins,
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement.take() {
        cancellation
            .retire()
            .expect("a refused reply retires after its source loan");
    }
    let (reply, incident) = reply.unwrap();
    assert!(!incident);
    assert_eq!(source.committed_allocation_words(), before_allocated);
    assert_eq!(source.region_set.heap_word_observation(), before_words);
    assert!(
        source
            .region_set
            .root_scan_identity(&lease)
            .unwrap()
            .same_publication(&before_identity)
    );
    let after = source.observation();
    assert_eq!(
        (
            after.allocated_backing_bytes,
            after.young_limit,
            after.old_limit,
            after.bin_vheap
        ),
        (
            before.allocated_backing_bytes,
            before.young_limit,
            before.old_limit,
            before.bin_vheap
        ),
    );

    let mut verifier = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut decoded = verifier.with_term_scope(|scope| scope.nil());
    let identity = PreparedTermBuildPlan::build(1, |builder, roots| {
        let value = builder.existing(roots.get(0).unwrap())?;
        builder.select_result(value)
    })
    .unwrap();
    verifier.with_term_scope(|mut scope| {
        scope
            .prepare_same_vm_owned_term_term_build(
                &lease,
                vec![reply.into_owned().unwrap()],
                identity,
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .install()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut decoded);
        let mut first = scope.nil();
        let mut second = scope.nil();
        assert!(
            scope
                .project_tuple_element_into(decoded, 0, &mut first)
                .unwrap()
        );
        assert!(
            scope
                .project_tuple_element_into(decoded, 1, &mut second)
                .unwrap()
        );
        assert_eq!(
            first, second,
            "repeated source pins retain their original alias"
        );
        scope
            .with_term_ref(first, |value| {
                assert_eq!(value.tuple_arity().unwrap(), Some(2));
                assert_eq!(
                    value
                        .with_tuple_element(0, |child| child.as_small())
                        .unwrap(),
                    Some(Some(42))
                );
                assert_eq!(
                    value
                        .with_tuple_element(1, |child| child.as_binary_bytes().unwrap())
                        .unwrap(),
                    Some(Some(vec![7; 1024]))
                );
            })
            .unwrap();
    });

    let pins = vec![capture(&mut source), capture(&mut source)];
    let mut retirement = None;
    let failure = verifier.with_term_scope(|mut scope| {
        scope.build_detached_reply_with_pins(
            &lease,
            reply_plan(),
            pins,
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            &mut retirement,
        )
    });
    if let Some(cancellation) = retirement.take() {
        cancellation
            .retire()
            .expect("the failed reply retires after its verifier loan");
    }
    let failure = failure.expect_err("foreign pins cannot authorize a reply from another owner");
    assert!(matches!(failure, ProcessDetachedReplyBuildFailure::Pins(_)));
    assert_eq!(source.region_set.heap_word_observation(), before_words);
}

#[test]
fn scratch_build_reuse_preserves_old_results_and_releases_large_backing() {
    let (_runtime, _owner, lease) = lease();
    let mut scratch = None;
    let mut outputs = Vec::new();
    for value in 0..8 {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let number = builder.small(value)?;
            let bytes = builder.binary(dreamvm_term::OwnedBinaryBytes::from_vec(vec![
                value
                    as u8;
                1024
            ]))?;
            let tuple = builder.tuple(&[number, bytes])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let (output, incident) = ProcessHeap::build_off_vm_owned_plan_with_scratch(
            &mut scratch,
            &lease,
            Vec::new(),
            plan,
            |_| -> Result<AtomIndex, Infallible> { unreachable!("no atoms") },
        )
        .unwrap_or_else(|failure| match failure.outcome {
            OffVmRecoverableOwnedTermBuildFailure::Retry { .. } => {
                panic!("bounded build {value} retries: {:?}", failure.preparation)
            }
            OffVmRecoverableOwnedTermBuildFailure::Fatal {
                retirement_incident,
            } => panic!(
                "bounded build {value} is fatal, incident={retirement_incident}, preparation={:?}",
                failure.preparation
            ),
        });
        assert!(!incident);
        let heap = scratch.as_ref().expect("the bounded empty heap is cached");
        let obs = heap.observation();
        assert_eq!(
            (
                obs.young_len,
                obs.old_len,
                obs.cold_allocation_words,
                obs.bin_vheap
            ),
            (0, 0, 0, 0)
        );
        assert_eq!(heap.committed_allocation_words(), 0);
        outputs.push(output);
    }
    // Import earlier immutable results only after later builds overwrite scratch.
    for (value, output) in outputs.into_iter().enumerate() {
        let mut verifier = ProcessHeap::new_in_term_domain(&lease).unwrap();
        let mut owners = Some(vec![output]);
        let mut plan = Some(
            PreparedTermBuildPlan::build(1, |builder, roots| {
                let value = builder.existing(roots.first().unwrap())?;
                builder.select_result(value)
            })
            .unwrap(),
        );
        verifier.with_term_scope(|mut scope| {
            let commit = scope
                .prepare_guarded_owned_term_term_build(
                    &lease,
                    &mut owners,
                    &mut plan,
                    |_| -> Result<AtomIndex, Infallible> { unreachable!("no atoms") },
                    |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
                .unwrap();
            let mut root = scope.nil();
            commit.into_parts().0.publish_into(&mut root);
            scope
                .with_term_ref(root, |term| {
                    assert_eq!(
                        term.with_tuple_element(0, |field| field.as_small())
                            .unwrap(),
                        Some(Some(value as i64))
                    );
                    assert_eq!(
                        term.with_tuple_element(1, |field| field.as_binary_bytes().unwrap())
                            .unwrap(),
                        Some(Some(vec![value as u8; 1024]))
                    );
                })
                .unwrap();
        });
    }
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let nil = builder.nil()?;
        let tuple = builder.tuple(&vec![nil; 20_000])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let (output, incident) = ProcessHeap::build_off_vm_owned_plan_with_scratch(
        &mut scratch,
        &lease,
        Vec::new(),
        plan,
        |_| -> Result<AtomIndex, Infallible> { unreachable!("no atoms") },
    )
    .unwrap_or_else(|_| panic!("the large build succeeds without retaining oversized scratch"));
    assert!(!incident);
    assert!(scratch.is_none());
    drop(output);
}

#[test]
fn scratch_install_retry_preserves_candidate_retirement_incident() {
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let nil = builder.nil()?;
        builder.select_result(nil)
    })
    .unwrap();
    let failure = ProcessHeap::off_vm_install_failure::<Infallible>(
        Vec::new(),
        plan,
        RegionSetFragmentInstallFailure {
            rejection: dreamvm_term::RegionSetFragmentInstallRejection::AllocationFailure,
            retirement_incident: true,
        },
    );
    assert!(failure.retirement_incident);
    assert!(matches!(
        failure.outcome,
        OffVmRecoverableOwnedTermBuildFailure::Retry { .. }
    ));
}

#[test]
fn scratch_build_drops_oversized_cold_capacity_and_recovers_after_refusal() {
    let (_runtime, _owner, lease) = lease();
    let mut scratch = None;
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let mut fields = Vec::new();
        for n in 0..4096 {
            fields.push(builder.integer_from_magnitude(false, &[n, 1])?);
        }
        let result = builder.tuple(&fields)?;
        builder.select_result(result)
    })
    .unwrap();
    let (large, incident) = ProcessHeap::build_off_vm_owned_plan_with_scratch(
        &mut scratch,
        &lease,
        Vec::new(),
        plan,
        |_| -> Result<AtomIndex, Infallible> { unreachable!("no atoms") },
    )
    .unwrap_or_else(|_| panic!("the cold-heavy build is valid"));
    assert!(!incident);
    assert!(
        scratch.is_none(),
        "a small direct graph must not pin a large cold directory"
    );
    drop(large);
    let expected = dreamvm_term::atom_registry::intern("scratch_retry_ok")
        .atom()
        .clone();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let atom = builder.atom(expected.clone())?;
        builder.select_result(atom)
    })
    .unwrap();
    let failure = ProcessHeap::build_off_vm_owned_plan_with_scratch(
        &mut scratch,
        &lease,
        Vec::new(),
        plan,
        |_| Err::<AtomIndex, _>(()),
    )
    .expect_err("resolver refusal preserves the recipe");
    let OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan } = failure.outcome else {
        panic!("resolver refusal precedes publication");
    };
    let (result, incident) = ProcessHeap::build_off_vm_owned_plan_with_scratch(
        &mut scratch,
        &lease,
        owned,
        plan,
        |atom| Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&atom)),
    )
    .unwrap_or_else(|_| panic!("the exact refused recipe succeeds after resolver recovery"));
    assert_eq!(result.as_portable_atom(), Some(&expected));
    assert!(!incident);
}
