//! Installed-provider census for reads through an existing literal Area binding.
#![cfg(feature = "collection-lease-observation")]
#![forbid(unsafe_code)]

use std::num::NonZeroU64;

use dreamvm_term::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue, ActivatedModuleLiteralSelection, AtomIndex,
    ExecutionWord, ModuleLiteralActivationIdentity, ModuleLiteralInput,
    RegionSetFragmentInstallVHeapBase, RegionSetInlineMapKey, RegionSetInlineMapQuery,
    RegionSetOwner, VmIdentityDomain, VmIdentityRuntimeOwner, execution_word_proof,
};
use erly_etf::Term as EtfTerm;

#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

fn query(
    owner: &RegionSetOwner,
    selection: &ActivatedModuleLiteralSelection<'_>,
    key: ExecutionWord,
) -> ExecutionWord {
    owner.with_owner_term_read_loan(|loan| {
        loan.with_term_ref(key, |key| {
            selection
                .with_term_ref(|map| {
                    match loan.exact_activated_map_query_bounded(
                        &map,
                        RegionSetInlineMapKey::Resident(&key),
                    ) {
                        ActivatedInlineMapQuery::Present(ActivatedInlineMapValue::Resident(
                            word,
                        )) => word,
                        other => {
                            panic!("an admitted compound value must reuse its Area: {other:?}")
                        }
                    }
                })
                .unwrap()
        })
        .unwrap()
    })
}

#[test]
fn bound_literal_map_reads_make_no_allocation_requests() {
    let _observation = ALLOCATOR.observe_global().unwrap();
    let before = dreamvm_alloc::thread_allocations();
    let positive = std::hint::black_box(vec![7_u8; 1024]);
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(positive);
    let mut direct = allocator_api2::vec::Vec::<u8, _>::new_in(dreamvm_alloc::capture_allocator());
    let before = dreamvm_alloc::thread_allocations();
    direct.try_reserve_exact(1024).unwrap();
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(direct);

    for pair_count in [32, 40] {
        let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
        let child = EtfTerm::Tuple(vec![EtfTerm::SmallInteger(19)]);
        let map = EtfTerm::Map(
            (0..pair_count)
                .map(|key| (EtfTerm::SmallInteger(key), child.clone()))
                .collect(),
        );
        let cohort = lease
            .activate_module_literal_image(
                &[
                    ModuleLiteralInput::etf(&map),
                    ModuleLiteralInput::etf(&child),
                ],
                ModuleLiteralActivationIdentity::new(
                    NonZeroU64::new(1).unwrap(),
                    NonZeroU64::new(1).unwrap(),
                ),
                |_| -> Result<AtomIndex, core::convert::Infallible> { unreachable!() },
            )
            .unwrap();
        let area = cohort.resident_literal_area().unwrap();
        area.enable_admission().unwrap();
        let map = cohort.select_role(&cohort.roles()[0]).unwrap();
        let child = cohort.select_role(&cohort.roles()[1]).unwrap();
        let prepared =
            ActivatedModuleLiteralSelection::prepare_same_vm_process_module_literal_batch_import(
                vec![child],
                &lease,
            )
            .unwrap();
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let commit = owner
            .install_prepared_same_vm_module_literal_batch(
                &lease,
                Box::new([]),
                prepared,
                RegionSetFragmentInstallVHeapBase::default(),
            )
            .unwrap();
        let original_map = owner.reused_module_literal_word(&map).unwrap();
        assert_ne!(original_map, commit.exported_roots[0]);
        drop(commit);
        area.close_admission();
        let key = execution_word_proof().small(17).unwrap();
        let expected = owner.with_owner_term_read_loan(|loan| {
            loan.with_term_ref_pair(original_map, key, |map, key| {
                match map.exact_map_query_bounded(RegionSetInlineMapKey::Resident(&key)) {
                    RegionSetInlineMapQuery::Present(Some(word)) => word,
                    other => panic!("the original Area retains the selected child: {other:?}"),
                }
            })
            .unwrap()
        });
        assert_eq!(query(&owner, &map, key), expected);
        let before = dreamvm_alloc::thread_allocations();
        for _ in 0..1000 {
            assert_eq!(std::hint::black_box(query(&owner, &map, key)), expected);
        }
        assert_eq!(dreamvm_alloc::thread_allocations() - before, 0);
        drop(owner);
    }
}
