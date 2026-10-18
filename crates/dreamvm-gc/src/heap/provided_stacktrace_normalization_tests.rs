use core::convert::Infallible;

use dreamvm_term::{
    PreparedTermBuildPlan, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner,
    atom_registry,
};

use super::*;

#[test]
fn normalization_preserves_source_and_caps_after_full_validation() {
    let vm = VmIdentityDomain::new();
    let runtime = VmIdentityRuntimeOwner::new(vm);
    let (_owner, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut heap = ProcessHeap::new_in_term_domain(&lease).unwrap();
    let module = atom_registry::intern("raise_trace_module").atom().clone();
    let function = atom_registry::intern("raise_trace_function").atom().clone();
    let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
        assert!(roots.is_empty());
        let module = builder.atom(module.clone())?;
        let function = builder.atom(function.clone())?;
        let zero = builder.small(0)?;
        let one = builder.small(1)?;
        let nil = builder.nil()?;
        let modern = builder.tuple(&[module, function, zero, nil])?;
        let legacy = builder.tuple(&[module, function, one])?;
        let tail = builder.cons(legacy, nil)?;
        let trace = builder.cons(modern, tail)?;
        builder.select_result(trace)
    })
    .unwrap();
    let mut trace = heap.with_term_scope(|scope| scope.nil());
    heap.with_term_scope(|mut scope| {
        let commit = scope
            .prepare_term_build(
                &lease,
                plan,
                TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([])).unwrap(),
                |atom: erly_symbols::Atom| {
                    Ok::<_, Infallible>(atom_registry::intern(atom.as_str()))
                },
                |_admission| Ok::<_, Infallible>(Rootset::with_capacity(0)),
            )
            .unwrap()
            .build()
            .unwrap();
        commit.into_parts().0.publish_into(&mut trace);
    });

    for (depth, expected_count) in [(2, 2), (1, 1)] {
        let mut normalized = heap.with_term_scope(|scope| scope.nil());
        heap.with_term_scope(|mut scope| {
            let prepared = scope
                .prepare_provided_stacktrace_normalization(trace, 2, true, depth)
                .unwrap()
                .expect("a legacy frame requires an OTP trace copy");
            let (plan, pins) = prepared.into_parts();
            let commit = scope
                .prepare_term_build_with_pins(
                    &lease,
                    plan,
                    pins,
                    |atom: erly_symbols::Atom| {
                        Ok::<_, Infallible>(atom_registry::intern(atom.as_str()))
                    },
                    |admission| {
                        admission.admit(trace).unwrap();
                        let mut roots = Rootset::with_capacity(1);
                        roots.push(&mut trace);
                        Ok::<_, Infallible>(roots)
                    },
                )
                .unwrap()
                .build()
                .unwrap();
            commit.into_parts().0.publish_into(&mut normalized);
        });

        heap.with_term_scope(|mut scope| {
            let observed = scope
                .with_term_ref(normalized, |list| {
                    let mut arities = Vec::new();
                    let visit = list
                        .visit_list(3, |item| {
                            let RegionSetListItem::Element(frame) = item else {
                                panic!("normalized trace must be a proper list")
                            };
                            arities.push(frame.tuple_arity().unwrap().unwrap());
                            assert_eq!(
                                frame
                                    .with_tuple_element(3, |location| location.class())
                                    .unwrap()
                                    .unwrap()
                                    .unwrap(),
                                LexicalTermClass::Nil
                            );
                            true
                        })
                        .unwrap();
                    assert_eq!(
                        visit,
                        RegionSetListVisit::Proper {
                            elements: expected_count
                        }
                    );
                    arities
                })
                .unwrap();
            assert_eq!(observed, vec![4; expected_count]);
            let original_arities = scope
                .with_term_ref(trace, |list| {
                    let mut arities = Vec::new();
                    list.visit_list(3, |item| {
                        if let RegionSetListItem::Element(frame) = item {
                            arities.push(frame.tuple_arity().unwrap().unwrap());
                        }
                        true
                    })
                    .unwrap();
                    arities
                })
                .unwrap();
            assert_eq!(original_arities, [4, 3]);
        });
    }
}
