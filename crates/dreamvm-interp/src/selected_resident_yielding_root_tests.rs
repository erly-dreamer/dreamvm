use core::num::NonZeroU64;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::{
    ResidentYieldingBif, ResidentYieldingMapSnapshotSlab, ResidentYieldingPortableHash,
    ResidentYieldingRootSlab, ResidentYieldingRootSlot, ResidentYieldingSemanticPair,
};
use dreamvm_error::{
    YieldingBifContinuation, YieldingBifStep, YieldingResumeContext, YieldingResumeFailure,
    YieldingRootId,
};

fn root(wrapper: u64, slot: usize, generation: u64) -> YieldingRootId {
    YieldingRootId::from_resident_parts(
        NonZeroU64::new(wrapper).unwrap(),
        slot,
        NonZeroU64::new(generation).unwrap(),
    )
}

struct DropProbe(Arc<AtomicBool>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl YieldingBifContinuation for DropProbe {
    fn resume(
        &mut self,
        _context: &mut YieldingResumeContext<'_>,
    ) -> Result<YieldingBifStep, YieldingResumeFailure> {
        Ok(YieldingBifStep::Yielded { reductions: 1 })
    }
}

#[test]
fn process_exit_between_slices_drops_host_state_with_the_exact_root_wrapper() {
    let proof = dreamvm_term::execution_word_proof();
    let dropped = Arc::new(AtomicBool::new(false));
    let vm = dreamvm_term::VmIdentityRuntimeOwner::new(dreamvm_term::VmIdentityDomain::new());
    let (_domain, lease) = vm.claim_term_domain_owner().unwrap();
    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(&lease).unwrap();
    let session = heap.with_term_scope(|mut scope| {
        scope
            .start_portable_hash_session(
                &lease,
                proof.small(23).unwrap(),
                dreamvm_term::RegionSetPortableHashAlgorithm::Hash2,
            )
            .unwrap()
    });
    let mut wrapper =
        ResidentYieldingBif::new_boxed(super::resident::yielding::ResidentYieldingBifInner {
            encode_fence: None,
            continuation: Some(Box::new(DropProbe(Arc::clone(&dropped)))),
            roots: ResidentYieldingRootSlab::from_slots(
                NonZeroU64::new(9).unwrap(),
                vec![ResidentYieldingRootSlot::new(NonZeroU64::MIN, None)],
            )
            .unwrap(),
            origin: None,
            map_snapshots: ResidentYieldingMapSnapshotSlab {
                wrapper_generation: NonZeroU64::new(9).unwrap(),
                slots: Vec::new(),
            },
            semantic_pair: ResidentYieldingSemanticPair::new(),
            portable_hash: ResidentYieldingPortableHash {
                identity: Some((
                    root(9, 0, 1),
                    dreamvm_error::YieldingPortableHashAlgorithm::Hash2,
                )),
                session: Some(session),
                semantic_root_admission: false,
            },
            trace_origin: None,
            match_spec_origin: None,
            match_spec_diagnostic_origin: None,
            trace_change: None,
            trace_admission: None,
            trace_admission_retry: None,
            parked_purpose: None,
            _thread_bound: core::marker::PhantomData,
        });
    let mut visited = 0;
    wrapper.visit_roots_mut(|_| visited += 1, |_, _, _, _, _| {}, |_, _, _, _, _, _| {});
    assert_eq!(visited, 1);

    drop(wrapper);
    drop(heap);
    assert!(dropped.load(Ordering::SeqCst));
}
