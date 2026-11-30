#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use std::mem::DropGuard;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use dreamvm_core_heap::term_cmp::term_eq_exact;
use dreamvm_core_heap::{AllocCategory, Binary, OverflowScratch, Processes, RegionOwner};
use dreamvm_core_word::{ATOM_OK, RawWord, SPACE_OLD, SPACE_YOUNG, TAG_OVERFLOW};

static ORIGIN_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn drop_guard_rolls_back_young_on_refusal_and_panic_with_zero_leak() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    {
        let mut owner = RegionOwner::with_capacity(8, 16);
        let kept = owner
            .try_alloc_tuple2(RawWord::atom(ATOM_OK), RawWord::small(42))
            .unwrap();
        assert_eq!(owner.young_used(), 3);

        // 1. Transactional refusal (`None`): partial allocations roll back cleanly.
        let refused = owner.try_transactional_young(|o| {
            let _partial1 = o.try_alloc_cons(RawWord::small(1), RawWord::nil())?; // 2 words -> 5
            let _partial2 = o.try_alloc_tuple2(RawWord::small(2), RawWord::small(3))?; // 3 words -> 8
            let _oom = o.try_alloc_cons(RawWord::small(4), RawWord::nil())?; // fails (> 8) -> None
            Some(_oom)
        });
        assert!(refused.is_none());
        assert_eq!(owner.young_used(), 3);

        // 2. Transactional panic unwind: DropGuard still restores watermark!
        let panic_res = catch_unwind(AssertUnwindSafe(|| {
            let _ = owner.try_transactional_young(|o| -> Option<RawWord> {
                let _partial = o.try_alloc_cons(RawWord::small(7), RawWord::nil())?;
                panic!("simulated mid-transaction fault");
            });
        }));
        assert!(panic_res.is_err());
        assert_eq!(owner.young_used(), 3);

        // Pre-existing object remains readable and exact.
        owner
            .with_turn_read(kept, |read, root| {
                assert_eq!(
                    read.tuple_element_1based(root, 1).unwrap().as_atom(),
                    Some(ATOM_OK)
                );
                assert_eq!(
                    read.tuple_element_1based(root, 2).unwrap().as_small(),
                    Some(42)
                );
            })
            .unwrap();
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn panicking_cold_destructor_is_contained_without_skipping_slab_or_binary_retirement() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    struct PanickingColdHandle {
        retired_counter: Arc<AtomicUsize>,
    }

    impl Drop for PanickingColdHandle {
        fn drop(&mut self) {
            self.retired_counter.fetch_add(1, Ordering::SeqCst);
            panic!("hostile cold resource destructor panic");
        }
    }

    let retired = Arc::new(AtomicUsize::new(0));
    let mut owner = RegionOwner::with_capacity(16, 32);
    let _bin_id = owner.bins.alloc_shared_bytes(&[0x5A; 256]);
    owner.note_refc_bin_young(256);
    assert!(Processes::live_bytes() > base_proc);
    assert_eq!(Binary::live_bytes(), base_bin + 256);

    // Ensure a panicking cold handle retired under DropGuard + catch_unwind
    // never prevents `RegionOwner` and `OffHeapBinTable` from retiring cleanly.
    let handle = PanickingColdHandle {
        retired_counter: Arc::clone(&retired),
    };
    let unwind = catch_unwind(AssertUnwindSafe(|| {
        let _owner_guard = DropGuard::new(owner, drop);
        let _cold_guard = DropGuard::new(handle, drop);
    }));
    assert!(unwind.is_err());
    assert_eq!(retired.load(Ordering::SeqCst), 1);
    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}

#[test]
fn overflow_scratch_spill_minor_gc_and_old_promotion_reclaim_all_origin_alloc_bytes() {
    let _guard = ORIGIN_LOCK.lock().unwrap();
    let base_proc = Processes::live_bytes();
    let base_bin = Binary::live_bytes();

    {
        // Tiny Young region (capacity 6 words) forces spill into `OverflowScratch`.
        let mut owner = RegionOwner::with_capacity(6, 32);
        owner.bin_vheap_limit = 128;

        let dead_bin_id = owner.bins.alloc_shared_bytes(&[0xEE; 192]);
        let _ = dead_bin_id;
        owner.note_refc_bin_young(192);

        let live_payload: Vec<u8> = (0u8..160).map(|i| i.wrapping_mul(13) ^ 0x3C).collect();
        let live_bin_id = owner.bins.alloc_shared_bytes(&live_payload);
        owner.note_refc_bin_young(live_payload.len());
        assert!(owner.needs_gc);
        assert_eq!(Binary::live_bytes(), base_bin + 192 + 160);

        let (mut root, ov_opt) = owner
            .with_heap_mut(|heap| {
                // First pair fits in Young (`0..3`), rest spills into OverflowScratch.
                let y_pair = heap.alloc_tuple2(RawWord::atom(ATOM_OK), RawWord::small(11));
                let spilled_bin = heap
                    .overflow_mut()
                    .alloc_refc_bin(live_payload.len(), live_bin_id);
                let spilled_tuple = heap.alloc_tuple2(y_pair, spilled_bin);
                heap.alloc_cons(spilled_tuple, RawWord::nil())
            })
            .unwrap();

        let ov = ov_opt.expect("small Young region must spill into OverflowScratch");
        assert_eq!(root.tag(), TAG_OVERFLOW);

        // Abandoned secondary OverflowScratch drops cleanly without leaking Processes bytes.
        let before_abandoned = Processes::live_bytes();
        {
            let mut abandoned_ov = OverflowScratch::with_capacity(128);
            let _ = abandoned_ov.alloc_tuple(&[RawWord::small(1), RawWord::small(2)]);
            assert!(Processes::live_bytes() > before_abandoned);
        }
        assert_eq!(Processes::live_bytes(), before_abandoned);

        // 1st Minor GC: materializes OverflowScratch into `SPACE_YOUNG`, sweeps dead RefcBin.
        let stats1 = owner.collect_minor(core::slice::from_mut(&mut root), Some(&ov));
        drop(ov);
        assert!(stats1.materialized_overflow_words > 0);
        assert_eq!(stats1.swept_offheap_bins, 1);
        assert_eq!(root.ptr_space(), SPACE_YOUNG);
        assert_eq!(Binary::live_bytes(), base_bin + 160);

        // Build an independent reference term in a second owner to verify structural `=:=`
        // (never assuming two equal boxed values share a RawWord pointer address across GC).
        let mut ref_owner = RegionOwner::with_capacity(32, 32);
        let ref_bin_id = ref_owner.bins.alloc_shared_bytes(&live_payload);
        let (ref_root, ref_ov) = ref_owner
            .with_heap_mut(|heap| {
                let y_pair = heap.alloc_tuple2(RawWord::atom(ATOM_OK), RawWord::small(11));
                let r_bin = heap
                    .overflow_mut()
                    .alloc_refc_bin(live_payload.len(), ref_bin_id);
                let t = heap.alloc_tuple2(y_pair, r_bin);
                heap.alloc_cons(t, RawWord::nil())
            })
            .unwrap();
        let mut ref_roots = [ref_root];
        ref_owner.collect_minor(&mut ref_roots, ref_ov.as_ref());
        drop(ref_ov);

        // 2nd Minor GC: promotes surviving mature graph + RefcBin vheap into `SPACE_OLD`.
        let stats2 = owner.collect_minor(core::slice::from_mut(&mut root), None);
        assert!(stats2.promoted_old_words > 0);
        assert_eq!(root.ptr_space(), SPACE_OLD);
        assert_eq!(owner.bin_vheap_young, 0);
        assert_eq!(owner.bin_vheap_old, 160);
        assert_eq!(Binary::live_bytes(), base_bin + 320);

        // Verify structural content via TurnRead + `term_eq_exact`, and verify zero-copy
        // `Arc<TrackedBinBox>` sharing after dropping `ref_owner`.
        let copied_ref = owner.copy_term_from(&mut ref_owner, ref_roots[0]);
        drop(ref_owner);
        assert_eq!(Binary::live_bytes(), base_bin + 320);
        owner
            .with_turn_read(root, |read, _| {
                assert!(term_eq_exact(read, None, root, copied_ref));
            })
            .unwrap();
        // Collect `copied_ref` away so only `owner`'s Old RefcBin survives:
        owner.collect_minor(core::slice::from_mut(&mut root), None);
        assert_eq!(Binary::live_bytes(), base_bin + 160);
    }

    assert_eq!(Processes::live_bytes(), base_proc);
    assert_eq!(Binary::live_bytes(), base_bin);
}
