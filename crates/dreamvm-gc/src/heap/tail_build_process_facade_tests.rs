use super::*;
use core::convert::Infallible;

fn cons_plan() -> PreparedTermBuildPlan {
    PreparedTermBuildPlan::build(1, |builder, roots| {
        let mut tail = builder.existing(roots.get(0).unwrap())?;
        let head = builder.small(7)?;
        for _ in 0..64 {
            tail = builder.cons(head, tail)?;
        }
        builder.select_result(tail)
    })
    .unwrap()
}

#[test]
fn rootless_boxed_leaf_capacity_receipt_rejects_changed_publication() {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let vm = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let leaf = builder.float(1.5)?;
            builder.select_result(leaf)
        })
        .unwrap();
        let pending = match scope
            .try_term_tail_build(
                &lease,
                plan,
                Vec::new(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
            )
            .unwrap_or_else(|_| panic!("the original boxed leaf recipe qualifies"))
        {
            ProcessRegionTermTailBuildAttempt::NeedsInventory(pending) => pending,
            _ => panic!("empty heap retains the boxed leaf capacity receipt"),
        };
        let replacement = PreparedTermBuildPlan::build(0, |builder, _| {
            let value = builder.small(7)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .unwrap();
        let _ = scope
            .prepare_term_build(
                &lease,
                replacement,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        assert!(matches!(
            scope.prepare_term_tail_build_with_inventory(
                &lease,
                pending,
                |_| -> Result<Rootset<'_>, Infallible> {
                    panic!("stale receipt refuses before root admission")
                },
            ),
            Err((
                _,
                ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::InvalidBuiltTerm,
                )
            ))
        ));
    });
}

#[test]
fn cons_inventory_refusal_retries_and_growth_preserves_unselected_roots() {
    let vm = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let mut accumulator = heap.with_term_scope(|scope| scope.nil());
    let mut unrelated = accumulator;
    let initial = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.small(99)?;
        let tuple = builder.tuple(&[value])?;
        builder.select_result(tuple)
    })
    .unwrap();
    heap.with_term_scope(|mut scope| {
        scope
            .prepare_term_build(
                &lease,
                initial,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                |_| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap()
            .into_parts()
            .0
            .publish_into(&mut unrelated);
    });
    let mut appended = 0;
    let mut grew = 0;
    let mut refused = false;
    for _ in 0..4 {
        heap.with_term_scope(|mut scope| {
            let capture = |scope: &mut ProcessTermScope<'_>| {
                let pin = scope
                    .with_term_ref(accumulator, |value| ProcessTermScope::pin_term_ref(&value))
                    .unwrap()
                    .unwrap();
                scope
                    .try_term_tail_build(
                        &lease,
                        cons_plan(),
                        vec![pin],
                        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    )
                    .unwrap_or_else(|_| panic!("the selected cons inputs qualify"))
            };
            let built = match capture(&mut scope) {
                ProcessRegionTermTailBuildAttempt::Appended(built) => {
                    appended += 1;
                    built
                }
                ProcessRegionTermTailBuildAttempt::NeedsInventory(mut pending) => {
                    if !refused {
                        let before = [accumulator, unrelated];
                        let failure =
                            scope.prepare_term_tail_build_with_inventory(&lease, pending, |_| {
                                Err::<Rootset<'_>, _>("inventory unavailable")
                            });
                        pending = match failure {
                            Err((
                                pending,
                                ProcessRegionTermTailInventoryFailure::Preparation(
                                    ProcessRegionTermBuildPreparationFailure::Inventory(
                                        "inventory unavailable",
                                    ),
                                ),
                            )) => pending,
                            _ => panic!("inventory refusal retains the exact prepared cons recipe"),
                        };
                        assert_eq!([accumulator, unrelated], before);
                        refused = true;
                    }
                    // The unchanged pending recipe retries under the complete
                    // inventory; a later fit retains every unselected root.
                    let prepared = match scope.prepare_term_tail_build_with_inventory(
                        &lease,
                        pending,
                        |admission| {
                            admission.admit(accumulator).unwrap();
                            admission.admit(unrelated).unwrap();
                            let mut roots = Rootset::with_capacity(2);
                            roots.push(&mut accumulator);
                            roots.push(&mut unrelated);
                            roots.retain_post_rewrite(ProcessRegionPostCollection::none());
                            Ok::<_, Infallible>(roots)
                        },
                    ) {
                        Ok(prepared) => prepared,
                        Err(_) => panic!("the original cons receipt admits its complete roots"),
                    };
                    let (built, objects, words, retirement_incident) =
                        prepared.build().unwrap().into_parts();
                    assert_eq!(objects, 64);
                    assert_eq!(words, 128);
                    assert!(!retirement_incident);
                    grew += 1;
                    built
                }
            };
            built.publish_into(&mut accumulator);
            scope
                .with_term_ref(unrelated, |term| {
                    assert_eq!(
                        term.with_tuple_element(0, |child| child.as_small())
                            .unwrap(),
                        Some(Some(99))
                    );
                })
                .unwrap();
        });
    }
    assert!(refused && appended > 0 && grew > 0);
    heap.with_term_scope(|mut scope| {
        scope
            .with_term_ref(accumulator, |term| {
                assert_eq!(
                    term.visit_list(256, |_| true).unwrap(),
                    RegionSetListVisit::Proper { elements: 256 }
                );
            })
            .unwrap();
    });
}

#[test]
fn encode_fence_retains_unprepared_tail_before_atom_resolution() {
    use core::num::NonZeroU64;
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let atom = dreamvm_term::atom_registry::intern("fenced_tail_recipe");
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.atom(atom.atom().clone())?;
        builder.select_result(value)
    })
    .unwrap();
    let before = heap.observation();
    let allocated = heap.committed_allocation_words();
    let serial = NonZeroU64::new(1).unwrap();
    let claim = heap.with_term_scope(|mut scope| scope.arm_encode_fence(&lease, serial).unwrap());
    let retained = heap.with_term_scope(|mut scope| {
        match scope.try_term_tail_build(
            &lease,
            plan,
            Vec::new(),
            |_| -> Result<AtomIndex, Infallible> {
                panic!("fenced tail preparation cannot resolve an atom")
            },
        ) {
            Err(ProcessRegionTermTailBuildFailure::Unprepared {
                plan,
                failure: ProcessRegionTermBuildPreparationFailure::EncodeFenced,
            }) => plan,
            _ => panic!("fencing retains the exact unprepared recipe"),
        }
    });
    assert_eq!(heap.observation(), before);
    assert_eq!(heap.committed_allocation_words(), allocated);
    heap.with_term_scope(|mut scope| scope.release_encode_fence(&lease, serial, &claim).unwrap());
    heap.with_term_scope(|mut scope| {
        let attempt = scope
            .try_term_tail_build(&lease, retained, Vec::new(), |value| {
                Ok::<_, Infallible>(dreamvm_term::atom_registry::intern_atom(&value))
            })
            .unwrap_or_else(|_| panic!("the unchanged atom recipe retries after fence release"));
        let ProcessRegionTermTailBuildAttempt::Appended(built) = attempt else {
            panic!("an immediate atom needs no heap capacity");
        };
        let mut word = scope.nil();
        built.publish_into(&mut word);
        assert_eq!(word, scope.atom(&atom).unwrap());
    });
}

#[test]
fn encode_fence_retains_prepared_tail_before_complete_inventory() {
    use core::num::NonZeroU64;
    let identity = dreamvm_term::VmIdentityDomain::new();
    let runtime = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let reference = identity.mint_ref([41, 7, 0]).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let reference = builder.reference(reference)?;
        builder.select_result(reference)
    })
    .unwrap();
    let pending = heap.with_term_scope(|mut scope| {
        match scope.try_term_tail_build(
            &lease,
            plan,
            Vec::new(),
            |_| -> Result<AtomIndex, Infallible> { unreachable!() },
        ) {
            Ok(ProcessRegionTermTailBuildAttempt::NeedsInventory(pending)) => pending,
            _ => panic!("the empty owner retains the complete reference recipe"),
        }
    });
    let before = heap.observation();
    let allocated = heap.committed_allocation_words();
    let serial = NonZeroU64::new(1).unwrap();
    let claim = heap.with_term_scope(|mut scope| scope.arm_encode_fence(&lease, serial).unwrap());
    let pending = heap.with_term_scope(|mut scope| {
        match scope.prepare_term_tail_build_with_inventory(
            &lease,
            pending,
            |_| -> Result<Rootset<'_>, Infallible> {
                panic!("fenced tail preparation cannot enumerate roots")
            },
        ) {
            Err((
                pending,
                ProcessRegionTermTailInventoryFailure::Build(
                    RegionSetTermBuildRejection::EncodeFenced,
                ),
            )) => pending,
            _ => panic!("the fence retains the exact prepared recipe"),
        }
    });
    assert_eq!(heap.observation(), before);
    assert_eq!(heap.committed_allocation_words(), allocated);
    heap.with_term_scope(|mut scope| scope.release_encode_fence(&lease, serial, &claim).unwrap());
    heap.with_term_scope(|mut scope| {
        let prepared = match scope.prepare_term_tail_build_with_inventory(&lease, pending, |_| {
            Ok::<_, Infallible>(Rootset::with_capacity(0))
        }) {
            Ok(prepared) => prepared,
            Err(_) => panic!("the exact reference receipt retries after fence release"),
        };
        let (_, objects, _, incident) = prepared.build().unwrap().into_parts();
        assert_eq!(objects, 1);
        assert!(!incident);
    });
}
