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
fn rootless_pid_capacity_receipt_rejects_changed_publication() {
    let identity = dreamvm_term::VmIdentityDomain::new();
    let vm = dreamvm_term::VmIdentityRuntimeOwner::new(identity.clone());
    let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
    let pid = identity.mint_pid(41, 7).unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    heap.with_term_scope(|mut scope| {
        let plan = PreparedTermBuildPlan::build(0, |builder, _| {
            let pid = builder.pid(pid)?;
            builder.select_result(pid)
        })
        .unwrap();
        let pending = match scope
            .try_rootless_pid_build(&lease, plan, |_| -> Result<AtomIndex, Infallible> {
                unreachable!()
            })
            .unwrap()
        {
            ProcessRegionRootlessPidBuildAttempt::NeedsInventory(pending) => pending,
            _ => panic!("empty heap retains the PID capacity receipt"),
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
            scope.prepare_rootless_pid_build_with_inventory(
                &lease,
                pending,
                |_| -> Result<Rootset<'_>, Infallible> {
                    panic!("stale receipt refuses before root admission")
                },
            ),
            Err(ProcessRegionRootlessPidBuildFailure::Build(
                RegionSetTermBuildRejection::InvalidBuiltTerm,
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
                    .try_bounded_cons_build(
                        &lease,
                        cons_plan(),
                        vec![pin],
                        |_| -> Result<AtomIndex, Infallible> { unreachable!() },
                    )
                    .unwrap()
            };
            let built = match capture(&mut scope) {
                ProcessRegionConsBuildAttempt::Appended(built) => {
                    appended += 1;
                    built
                }
                ProcessRegionConsBuildAttempt::NeedsGrowth(mut pending) => {
                    let mut attempted_work = 0_usize;
                    if !refused {
                        scope
                            .charge_bounded_cons_growth_attempt(&lease, &pending, 2, |work| {
                                attempted_work = attempted_work.saturating_add(work);
                            })
                            .unwrap();
                        assert!(attempted_work >= 64 * 8);
                        let before = [accumulator, unrelated];
                        let failure = scope.grow_bounded_cons_build(&lease, pending, None, |_| {
                            Err::<(Rootset<'_>, ProcessRegionPostCollection<'_>), _>(
                                "inventory unavailable",
                            )
                        });
                        assert!(matches!(
                            failure,
                            Err(ProcessRegionConsGrowthFailure::Inventory(
                                "inventory unavailable"
                            ))
                        ));
                        assert_eq!([accumulator, unrelated], before);
                        refused = true;
                        pending = match capture(&mut scope) {
                            ProcessRegionConsBuildAttempt::NeedsGrowth(pending) => pending,
                            _ => panic!("refusal preserves the exhausted owner"),
                        };
                    }
                    // A refused attempt is still charged. Retrying its
                    // conserved owner receives a fresh prepublication charge.
                    let before_retry = attempted_work;
                    scope
                        .charge_bounded_cons_growth_attempt(&lease, &pending, 2, |work| {
                            attempted_work = attempted_work.saturating_add(work);
                        })
                        .unwrap();
                    assert!(attempted_work > before_retry);
                    let (built, work, retirement_incident) = scope
                        .grow_bounded_cons_build(&lease, pending, None, |admission| {
                            admission.admit(accumulator).unwrap();
                            admission.admit(unrelated).unwrap();
                            let mut roots = Rootset::with_capacity(2);
                            roots.push(&mut accumulator);
                            roots.push(&mut unrelated);
                            Ok::<_, Infallible>((roots, ProcessRegionPostCollection::none()))
                        })
                        .unwrap();
                    assert!(work > 0);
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
