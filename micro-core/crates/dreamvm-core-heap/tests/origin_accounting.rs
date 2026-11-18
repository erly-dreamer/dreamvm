#![forbid(unsafe_code)]

use dreamvm_core_heap::{AllocCategory, Binary, Processes, RegionOwner};
use dreamvm_core_word::RawWord;

#[test]
fn process_and_binary_origin_alloc_categories_return_to_zero_on_drop() {
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);

    {
        let mut owner = RegionOwner::with_capacity(64, 128);
        // `young` (64 * 8 = 512B) + `spare_young` (64 * 8 = 512B) + `old` (128 * 8 = 1024B) = 2048B
        assert_eq!(Processes::live_bytes(), (64 + 64 + 128) * 8);

        let dead_bin = owner.try_alloc_refc_bin(&[0xAA; 256]).unwrap();
        let live_bin = owner.try_alloc_refc_bin(&[0xBB; 512]).unwrap();
        let _ = dead_bin;
        assert_eq!(Binary::live_bytes(), 256 + 512);

        // Minor GC sweeps `dead_bin` (256B), leaving exact 512B in `Binary::live_bytes()`!
        let mut roots = [live_bin];
        let stats = owner.collect_minor(&mut roots, None);
        assert_eq!(stats.swept_offheap_bins, 1);
        assert_eq!(Binary::live_bytes(), 512);

        // Cross-actor message copy shares `Arc<TrackedBinBox>` zero-copy without doubling `Binary::live_bytes()`!
        let mut receiver = RegionOwner::with_capacity(32, 32);
        let copied = receiver.copy_term_from(&mut owner, roots[0]);
        let _ = copied;
        assert_eq!(Binary::live_bytes(), 512);
        assert!(Processes::live_bytes() > 2048);

        // Also exercise an inline tuple to ensure GC + drop leaves zero leaked bytes.
        let _ = receiver.try_alloc_tuple2(RawWord::small(1), RawWord::small(2));
    }

    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
}
