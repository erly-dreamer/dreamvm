//! Installed-provider law for imported and newly allocated Fragment backing.

#[cfg(not(feature = "jemalloc-provider"))]
use std::alloc::System;

use dreamvm_alloc::{AllocationCategory, VmAccounting};
use dreamvm_term::external_manifest::ExternalManifestVmOwner;
use dreamvm_term::{
    FragmentObjectShape, FragmentRootShape, FragmentVmOwner, ObjectKind, PreparedTermBuildPlan,
    RegionSetFragmentInstallVHeapBase, RegionSetOwner, SegmentId, SharedFragmentRoot,
    SharedImmutableFragment, TermBuildRootMap, VmIdentityDomain, VmIdentityRuntimeOwner, WordCount,
    WordOffset, execution_word_proof,
};

// Run against both providers: the system backend (slim index) by default, the
// jemalloc origin arenas with `--features jemalloc-provider`.
#[cfg(not(feature = "jemalloc-provider"))]
#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<System> = dreamvm_alloc::Allocator::system();

#[cfg(feature = "jemalloc-provider")]
#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<tikv_jemallocator::Jemalloc> =
    dreamvm_alloc::Allocator::from_allocator(tikv_jemallocator::Jemalloc);

fn one_root(shared: SharedImmutableFragment) -> SharedFragmentRoot {
    let mut roots = shared
        .publish_roots()
        .expect("publish the one root")
        .into_roots();
    let root = roots.pop().expect("one exported root");
    assert!(roots.is_empty());
    root
}

#[test]
fn imported_and_detached_fragments_keep_original_allocation_until_final_drop() {
    let observation = ALLOCATOR
        .observe_global()
        .expect("this test executable installs the observing allocator");
    let importer = VmAccounting::new();
    let destination = VmAccounting::new();
    // Only this isolated test adapter claims complete context coverage. Neither
    // ordinary VM construction nor the production memory query is certified.
    importer.certify_complete_contexts(observation);
    destination.certify_complete_contexts(observation);
    let imported_system = importer.context(AllocationCategory::Other);
    let destination_processes = destination.context(AllocationCategory::Processes);
    let destination_code = destination.context(AllocationCategory::Code);

    let vm = VmIdentityDomain::new();
    let (_manifest_owner, manifest_domain) =
        ExternalManifestVmOwner::new(vm.clone()).expect("manifest domain");
    let (_fragment_owner, fragment_domain) =
        FragmentVmOwner::new(vm, manifest_domain).expect("fragment domain");
    let importer_base = importer.snapshot().expect("importer baseline").system;
    let destination_base = destination
        .snapshot()
        .expect("destination baseline")
        .processes;

    let proof = execution_word_proof();
    let candidate = imported_system.with_scope(|| {
        let segment = SegmentId::new(1).expect("segment one");
        let offset = WordOffset::new(0).expect("offset zero");
        let words = vec![
            proof
                .fragment_header(ObjectKind::Tuple, 0)
                .expect("empty tuple header"),
        ];
        let starts = vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)];
        let storage = proof.structural_fragment_segment(
            segment,
            WordCount::new(1).expect("one word"),
            words,
            starts,
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment, offset);
        proof.fragment_storage_seal_candidate(vec![storage], vec![root])
    });
    assert!(
        importer.snapshot().expect("imported buffers").system > importer_base,
        "the supplied std buffers belong to their original account"
    );

    let imported_root = destination_processes.with_scope(|| {
        let (storage, _) = candidate
            .seal()
            .expect("validate imported storage")
            .into_parts();
        let manifest = fragment_domain
            .empty_local_manifest()
            .expect("empty manifest");
        let shared = fragment_domain
            .begin_local(storage, manifest)
            .expect("admit imported backing")
            .seal()
            .expect("seal imported backing")
            .into_shared()
            .expect("share imported backing");
        one_root(shared)
    });
    assert!(
        importer.snapshot().expect("shared imported backing").system > importer_base,
        "sharing under another VM account does not reattribute supplied backing"
    );
    assert!(
        destination
            .snapshot()
            .expect("shared control backing")
            .processes
            > destination_base,
        "new Fragment controls belong to their admitting account"
    );

    // A final release on another thread, under yet another ambient category,
    // must retire the allocations from their original accounts.
    std::thread::spawn(move || destination_code.with_scope(|| drop(imported_root)))
        .join()
        .expect("imported final release thread");
    assert_eq!(
        importer.snapshot().expect("imported final release").system,
        importer_base
    );
    assert_eq!(
        destination
            .snapshot()
            .expect("imported controls released")
            .processes,
        destination_base
    );

    let term_vm = VmIdentityDomain::new();
    let runtime_owner = VmIdentityRuntimeOwner::new(term_vm);
    let (_term_owner, lease) = runtime_owner
        .claim_term_domain_owner()
        .expect("term domain owner");
    let before_detach = destination.snapshot().expect("detach baseline").processes;
    let detached_root = destination_processes.with_scope(|| {
        let mut region = RegionSetOwner::new_empty(&lease).expect("empty RegionSet");
        let plan = PreparedTermBuildPlan::build(0, |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.small(41)?;
            let tuple = builder.tuple(&[value])?;
            builder.select_result(tuple)
        })
        .expect("build tuple plan")
        .prepare_same_vm_process_term_build(
            |_| -> Result<_, core::convert::Infallible> {
                unreachable!("the tuple contains no atoms")
            },
            TermBuildRootMap::from_complete_inventory_ordinals(0, Box::new([]))
                .expect("empty root inventory"),
        )
        .expect("prepare tuple plan");
        let built = region
            .install_prepared_term_build(
                &lease,
                Box::new([]),
                RegionSetFragmentInstallVHeapBase::default(),
                plan,
            )
            .expect("install tuple");
        let mut retirement = None;
        let detached = region
            .detach_fragment_root_batch(&lease, &[built.exported_root], &mut retirement)
            .result
            .expect("detach tuple Fragment");
        drop(region);
        if let Some(cancellation) = retirement
            && let Err(payload) = cancellation.retire()
        {
            std::panic::resume_unwind(payload);
        }
        let shared = detached
            .fragment
            .into_shared()
            .expect("share detached backing");
        one_root(shared)
    });
    assert!(
        destination
            .snapshot()
            .expect("retained detached backing")
            .processes
            > before_detach,
        "newly allocated Fragment payload retains the original process account"
    );
    std::thread::spawn(move || drop(detached_root))
        .join()
        .expect("detached final release thread");
    assert_eq!(
        destination
            .snapshot()
            .expect("detached final release")
            .processes,
        before_detach
    );
}
