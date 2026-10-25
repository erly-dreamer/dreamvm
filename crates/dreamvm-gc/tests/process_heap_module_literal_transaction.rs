//! Process-heap transaction coverage for activated module literals.

use core::{convert::Infallible, num::NonZeroU64};

use dreamvm_gc::{
    INITIAL_HEAP_SIZE, ProcessHeap, ProcessRegionCollectionCapacity, ProcessRegionPostCollection,
    Rootset,
};
use dreamvm_term::{
    ActivatedModuleLiteralCohort, ActivatedModuleLiteralSelection, AtomIndex,
    ModuleLiteralActivationIdentity, ModuleLiteralInput,
    ModuleLiteralValueBatchPreparationRejection, OwnedBinaryBytes, PreparedModuleLiteralValueBatch,
    PreparedTermBuildPlan, RegionSetCollectionKind, RegionSetCollectionRootRange,
    RegionSetTermRefRejection, SchedulerTermLease, TermBuildRootMap, VmIdentityDomain,
    VmIdentityRuntimeOwner, atom_registry,
};
use erly_etf::Term as EtfTerm;

fn activation(generation: u64) -> ModuleLiteralActivationIdentity {
    ModuleLiteralActivationIdentity::new(
        NonZeroU64::new(1).unwrap(),
        NonZeroU64::new(generation).unwrap(),
    )
}

fn prepare_roles(
    cohort: &ActivatedModuleLiteralCohort,
    roles: &[usize],
    lease: &SchedulerTermLease,
) -> PreparedModuleLiteralValueBatch {
    let selections = roles
        .iter()
        .map(|role| {
            cohort
                .roles()
                .get(*role)
                .and_then(|role| cohort.select_role(role))
                .expect("dense role belongs to its exact activation")
        })
        .collect();
    ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
        selections, lease,
    )
    .unwrap()
}

#[test]
fn direct_binary_builder_settles_all_five_vheap_policy_words_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));
    let policy_before = heap.observation();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let binary = builder.binary(OwnedBinaryBytes::from_vec(vec![0x5a; 65]))?;
        builder.select_result(binary)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    commit.into_parts().0.publish_into(&mut output);

    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap + 65 / 8);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );
    heap.with_term_scope(|mut scope| scope.with_term_ref(output, |term| assert!(!term.is_nil())))
        .unwrap();
}

#[test]
fn transient_nested_pin_rewrites_only_the_complete_inventory_prefix() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let initial_plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let head = builder.small(17)?;
        let nil = builder.nil()?;
        let list = builder.cons(head, nil)?;
        let outer = builder.tuple(&[list])?;
        builder.select_result(outer)
    })
    .unwrap();
    let initial = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    initial_plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut outer = heap.with_term_scope(|scope| scope.nil());
    initial.into_parts().0.publish_into(&mut outer);
    let pin = heap
        .with_term_scope(|mut scope| {
            scope.with_term_ref(outer, |outer| {
                outer
                    .with_tuple_element(0, |nested| {
                        dreamvm_gc::ProcessTermScope::pin_term_ref(&nested).unwrap()
                    })
                    .unwrap()
                    .unwrap()
            })
        })
        .unwrap();
    let alias_plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let nested = builder.existing(roots.get(0).unwrap())?;
        let aliases = builder.tuple(&[nested, nested])?;
        builder.select_result(aliases)
    })
    .unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build_with_pins(
                    &lease,
                    alias_plan,
                    vec![pin],
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |admission| {
                        admission.admit(outer)?;
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut outer);
                        Ok::<_, dreamvm_term::RegionRootValidationRejection>(roots)
                    },
                )
                .unwrap()
                .build()
        })
        .unwrap();
    let mut output = heap.with_term_scope(|scope| scope.nil());
    commit.into_parts().0.publish_into(&mut output);

    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(outer, output, |outer, output| {
                assert_eq!(outer.tuple_arity().unwrap(), Some(1));
                assert_eq!(output.tuple_arity().unwrap(), Some(2));
                output
                    .with_tuple_element(0, |left| {
                        output
                            .with_tuple_element(1, |right| {
                                assert!(left.exact_equal(&right).unwrap());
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
fn resident_control_non_value_and_built_tuple_partition_are_owner_bound() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let non_value = scope.non_value();
        assert!(scope.is_non_value(non_value).unwrap());
        assert!(!scope.is_non_value(scope.nil()).unwrap());
        assert_eq!(
            scope.with_term_ref(non_value, |_| ()),
            Err(RegionSetTermRefRejection::NonValue)
        );
    });

    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let module = builder.atom(atom_registry::intern("module").atom().clone())?;
        let formatter = builder.atom(atom_registry::intern("erl_erts_errors").atom().clone())?;
        let error_info = builder.singleton_map(module, formatter)?;
        let roles = builder.tuple(&[error_info, error_info])?;
        builder.select_result(roles)
    })
    .unwrap();
    let built = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    plan,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap()
        .into_parts()
        .0;
    let mut outputs = heap.with_term_scope(|scope| [scope.nil(); 2]);
    // Keep the admission custody with the unpacked roots through their owner-bound check.
    let _literal_area_admissions = heap
        .with_term_scope(|mut scope| scope.unpack_built_tuple_into(built, &mut outputs).unwrap());
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(outputs[0], outputs[1], |left, right| {
                assert!(left.exact_equal(&right).unwrap());
            })
            .unwrap();
    });

    let wrong_arity = PreparedTermBuildPlan::build(0, |builder, _roots| {
        let value = builder.small(17)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    let built = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_term_build(
                    &lease,
                    wrong_arity,
                    TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
        })
        .unwrap()
        .into_parts()
        .0;
    let mut unchanged =
        heap.with_term_scope(|scope| [scope.small(91).unwrap(), scope.small(92).unwrap()]);
    let before = unchanged;
    let rejection = heap.with_term_scope(|mut scope| {
        scope
            .unpack_built_tuple_into(built, &mut unchanged)
            .unwrap_err()
    });
    assert_eq!(
        rejection,
        dreamvm_gc::ProcessBuiltTupleProjectionRejection::Arity {
            expected: 2,
            observed: 1,
        }
    );
    assert_eq!(unchanged, before);
}

#[test]
fn activated_module_literal_batch_preserves_alias_locus_and_hamt_roles() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let first_equal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(29)]);
    let second_equal = first_equal.clone();
    let hamt = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let tuple_cohort = lease
        .activate_module_literal_image(
            &[
                ModuleLiteralInput::etf(&first_equal),
                ModuleLiteralInput::etf(&second_equal),
            ],
            activation(1),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let hamt_cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&hamt)], activation(2), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    assert_eq!(tuple_cohort.roles().len(), 2);
    assert_eq!(hamt_cohort.roles().len(), 1);
    let tuple_roles = tuple_cohort.roles();
    let hamt_roles = hamt_cohort.roles();
    let prepared =
        ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[0]).unwrap(),
                tuple_cohort.select_role(&tuple_roles[1]).unwrap(),
                hamt_cohort.select_role(&hamt_roles[0]).unwrap(),
            ],
            &lease,
        )
        .unwrap();

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let policy_before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(built.len(), 4);
    assert_eq!(report.exported_roots, 3);
    assert_eq!(report.imported_young_binary_words, 0);
    assert_eq!(report.imported_young_binary_leases, 0);
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    let mut outputs = heap.with_term_scope(|scope| [scope.nil(); 4]);
    for (built, slot) in built.into_values().zip(outputs.iter_mut()) {
        built.publish_into(slot);
    }
    assert_eq!(outputs[0], outputs[1], "repeated roles preserve one alias");
    assert_ne!(
        outputs[0], outputs[2],
        "equal values at distinct image loci remain distinct"
    );
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref_pair(outputs[0], outputs[2], |left, right| {
                assert_eq!(left.tuple_arity().unwrap(), Some(1));
                assert_eq!(right.tuple_arity().unwrap(), Some(1));
                left.with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
                right
                    .with_tuple_element(0, |value| assert_eq!(value.as_small(), Some(29)))
                    .unwrap()
                    .unwrap();
            })
            .unwrap();
        scope.with_term_ref(outputs[3], |_| ()).unwrap();
    });
}

#[test]
fn nested_sibling_hamts_reuse_one_activation_cohort_across_aliases() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let left = EtfTerm::Map(
        (0_u8..33)
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 1)]),
                )
            })
            .collect(),
    );
    let right = EtfTerm::Map(
        (0_u8..33)
            .rev()
            .map(|key| {
                (
                    EtfTerm::SmallInteger(key),
                    EtfTerm::Tuple(vec![EtfTerm::SmallInteger(key + 2)]),
                )
            })
            .collect(),
    );
    let nested = EtfTerm::Tuple(vec![left, right]);
    let cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&nested)], activation(6), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let prepared = prepare_roles(&cohort, &[0, 0], &lease);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(report.exported_roots, 1);
    let mut outputs = heap.with_term_scope(|scope| [scope.nil(); 2]);
    for (built, output) in built.into_values().zip(outputs.iter_mut()) {
        built.publish_into(output);
    }
    assert_eq!(outputs[0], outputs[1]);
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(outputs[0], |root| {
                assert_eq!(root.tuple_arity().unwrap(), Some(2));
            })
            .unwrap();
    });
}

#[test]
fn activated_module_literal_batch_foreign_vm_rejects_before_inventory() {
    let source_vm = VmIdentityDomain::new();
    let source_runtime = VmIdentityRuntimeOwner::new(source_vm);
    let (_source_domain, source_lease) = source_runtime.claim_term_domain_owner().unwrap();
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(41)]);
    let source_cohort = source_lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(3),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let destination_runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_destination_domain, destination_lease) =
        destination_runtime.claim_term_domain_owner().unwrap();
    let destination = ProcessHeap::new_in_term_domain(&destination_lease).unwrap();
    let policy_before = destination.observation();
    let source_role = source_cohort.roles().first().unwrap();
    let failure =
        match ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
            vec![source_cohort.select_role(source_role).unwrap()],
            &destination_lease,
        ) {
            Ok(_) => panic!("a foreign activated batch must not prepare"),
            Err(failure) => failure,
        };
    assert_eq!(
        failure,
        ModuleLiteralValueBatchPreparationRejection::SourceVmMismatch
    );
    assert_eq!(destination.observation(), policy_before);

    let mut source_heap = ProcessHeap::new_in_term_domain(&source_lease).unwrap();
    let surviving_source = prepare_roles(&source_cohort, &[0], &source_lease);
    let committed = source_heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(
                    &source_lease,
                    surviving_source,
                    |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, _, _) = committed.into_parts();
    let mut output = source_heap.with_term_scope(|scope| scope.nil());
    built
        .into_values()
        .next()
        .unwrap()
        .publish_into(&mut output);
    source_heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(output, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

fn install_resident_tuple(
    heap: &mut ProcessHeap,
    lease: &dreamvm_term::SchedulerTermLease,
) -> dreamvm_term::ExecutionWord {
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let value = builder.small(71)?;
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

#[test]
fn fused_module_literal_build_rewrites_complete_roots_and_publishes_once() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000));
    let mut existing = install_resident_tuple(&mut heap, &lease);
    // Bound the current physical word capacity by the entire backing extent.
    // The incoming literal alone exceeds it, so this remains a moving law
    // even when ordinary small imports use the canonical fitting tail.
    let literal_fields = heap.observation().allocated_backing_bytes
        / core::mem::size_of::<dreamvm_term::ExecutionWord>()
        + 1;
    let literal = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(79); literal_fields]);
    let cohort = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&literal)],
            activation(4),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let imported = prepare_roles(&cohort, &[0, 0], &lease);
    let plan = PreparedTermBuildPlan::build(2, |builder, roots| {
        let left = builder.existing(roots.get(0).unwrap())?;
        let right = builder.existing(roots.get(1).unwrap())?;
        let result = builder.tuple(&[left, right])?;
        builder.select_result(result)
    })
    .unwrap();

    let stale = existing;
    let policy_before = heap.observation();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_term_build(
                    &lease,
                    imported,
                    plan,
                    |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    |_admission| {
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut existing);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, report, objects, words, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    assert_eq!(report.exported_roots, 1);
    assert_eq!(objects, 1);
    assert_eq!(words, 3);
    assert_ne!(existing, stale, "the sole swap rewrites the complete root");
    let policy_after = heap.observation();
    assert_eq!(policy_after.bin_vheap, policy_before.bin_vheap);
    assert_eq!(policy_after.bin_vheap_size, policy_before.bin_vheap_size);
    assert_eq!(policy_after.bin_old_vheap, policy_before.bin_old_vheap);
    assert_eq!(
        policy_after.bin_old_vheap_size,
        policy_before.bin_old_vheap_size
    );
    assert_eq!(
        policy_after.min_bin_vheap_size,
        policy_before.min_bin_vheap_size
    );

    let mut output = heap.with_term_scope(|scope| scope.nil());
    built.publish_into(&mut output);
    let mut left = heap.with_term_scope(|scope| scope.nil());
    let mut right = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        assert!(
            scope
                .project_tuple_element_into(output, 0, &mut left)
                .unwrap()
        );
        assert!(
            scope
                .project_tuple_element_into(output, 1, &mut right)
                .unwrap()
        );
        assert_eq!(left, right, "repeated activated roles retain one locus");
        scope
            .with_term_ref(left, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(literal_fields));
            })
            .unwrap();
        scope
            .with_term_ref(existing, |term| {
                assert_eq!(term.tuple_arity().unwrap(), Some(1));
            })
            .unwrap();
    });
}

#[test]
fn fused_module_literal_inventory_rejection_preserves_roots_and_all_vheap_words() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let cohort = lease
        .activate_module_literal_image(
            &[ModuleLiteralInput::etf(&EtfTerm::Binary(vec![0x5a; 65]))],
            activation(5),
            |atom| Ok::<_, Infallible>(atom_registry::intern_atom(&atom)),
        )
        .unwrap();
    let imported = prepare_roles(&cohort, &[0], &lease);
    let plan = PreparedTermBuildPlan::build(1, |builder, roots| {
        let left = builder.existing(roots.get(0).unwrap())?;
        let right = builder.existing(roots.get(0).unwrap())?;
        let result = builder.tuple(&[left, right])?;
        builder.select_result(result)
    })
    .unwrap();

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    assert_eq!(
        heap.with_term_scope(|mut scope| scope.set_min_bin_vheap_size(50_000)),
        dreamvm_gc::BIN_VH_MIN_SIZE
    );
    let existing = install_resident_tuple(&mut heap, &lease);
    let root_before = existing;
    let policy_before = heap.observation();
    let failure = heap.with_term_scope(|mut scope| {
        match scope.prepare_same_vm_module_literal_term_build(
            &lease,
            imported,
            plan,
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            |_admission| Err::<Rootset<'_>, _>("reject exact inventory"),
        ) {
            Ok(_) => panic!("the injected root-inventory rejection must fail preparation"),
            Err(failure) => failure,
        }
    });
    assert!(matches!(
        failure,
        dreamvm_gc::ProcessRegionModuleLiteralTermBuildPreparationFailure::Inventory(
            "reject exact inventory"
        )
    ));
    assert_eq!(existing, root_before);
    assert_eq!(heap.observation(), policy_before);
}

#[test]
fn module_literal_subgraph_excluded_from_gc_limits() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let nested = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(3)]),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(5)],
            tail: Box::new(EtfTerm::Nil),
        },
    ]);
    let cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&nested)], activation(7), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    let prepared = prepare_roles(&cohort, &[0], &lease);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, _report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    let mut root = heap.with_term_scope(|scope| scope.nil());
    for built in built.into_values() {
        built.publish_into(&mut root);
    }

    // Run Full GC
    heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Full, |admission| {
        admission.admit(root).unwrap();
        let mut roots = Rootset::with_capacity(1);
        roots.push(&mut root);
        Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
    })
    .unwrap();

    let obs = heap.observation();
    assert_eq!(obs.young_limit, INITIAL_HEAP_SIZE);
    assert_eq!(obs.max_heap_young_limit, INITIAL_HEAP_SIZE);

    // Run Minor GC
    heap.collect_with_region_root_inventory(&lease, RegionSetCollectionKind::Minor, |admission| {
        admission.admit(root).unwrap();
        let mut roots = Rootset::with_capacity(1);
        roots.push(&mut root);
        Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
    })
    .unwrap();

    let obs = heap.observation();
    assert_eq!(obs.young_limit, INITIAL_HEAP_SIZE);
    assert_eq!(obs.max_heap_young_limit, INITIAL_HEAP_SIZE);
}

#[test]
fn module_literal_in_excluded_inbox_root_does_not_panic_during_collection() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let nested = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Tuple(vec![EtfTerm::SmallInteger(2), EtfTerm::SmallInteger(3)]),
        EtfTerm::List {
            elements: vec![EtfTerm::SmallInteger(4), EtfTerm::SmallInteger(5)],
            tail: Box::new(EtfTerm::Nil),
        },
    ]);
    let cohort = lease
        .activate_module_literal_image(&[ModuleLiteralInput::etf(&nested)], activation(8), |atom| {
            Ok::<_, Infallible>(atom_registry::intern_atom(&atom))
        })
        .unwrap();
    cohort
        .resident_literal_area()
        .expect("the nested tuple and list have a complete literal area")
        .enable_admission()
        .unwrap();
    let prepared = prepare_roles(&cohort, &[0], &lease);

    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let commit = heap
        .with_term_scope(|mut scope| {
            scope
                .prepare_same_vm_module_literal_batch_install(&lease, prepared, |_admission| {
                    Ok::<_, Infallible>(Rootset::with_capacity(0))
                })
                .unwrap()
                .install()
        })
        .unwrap();
    let (built, _report, retirement_incident) = commit.into_parts();
    assert!(!retirement_incident);
    let mut literal_root = heap.with_term_scope(|scope| scope.nil());
    let mut built_values = built.into_values();
    let built = built_values
        .next()
        .expect("the selected literal role produces one process value");
    let (fragment_span, literal_area_admission) =
        built.publish_into_with_fragment_span(&mut literal_root);
    assert!(fragment_span.is_none());
    assert!(built_values.next().is_none());
    assert!(!literal_area_admission.is_empty());
    // Root publication is complete, so release producer admission custody.
    drop(built_values);
    drop(literal_area_admission);
    let mut ordinary_root = heap.with_term_scope(|scope| scope.small(42).unwrap());

    let cap = cohort.lexical_semantic_capability();
    for kind in [
        RegionSetCollectionKind::Minor,
        RegionSetCollectionKind::Full,
    ] {
        let commit = heap
            .with_term_scope(|mut scope| {
                scope.collect_with_region_root_inventory_and_max_heap_semantics_lexical(
                    &lease,
                    &cap,
                    kind,
                    INITIAL_HEAP_SIZE,
                    ProcessRegionCollectionCapacity::default(),
                    |admission| {
                        admission.admit(ordinary_root).unwrap();
                        admission.admit(literal_root).unwrap();
                        let mut roots = Rootset::with_capacity(2);
                        roots.push(&mut ordinary_root);
                        roots.push(&mut literal_root);
                        Ok::<_, Infallible>((
                            roots,
                            ProcessRegionPostCollection::none(),
                            Some(RegionSetCollectionRootRange::new(1, 1)),
                        ))
                    },
                )
            })
            .unwrap();

        assert_eq!(commit.excluded.young_heap_words_before, 0);
        let obs = heap.observation();
        assert_eq!(obs.young_limit, INITIAL_HEAP_SIZE);
        assert_eq!(obs.max_heap_young_limit, INITIAL_HEAP_SIZE);
    }
}
