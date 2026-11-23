#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

use dreamvm_core_heap::ets_full::{EtsTable, EtsTableType};
use dreamvm_core_heap::{AllocCategory, Binary, Ets, Processes, RegionOwner};
use dreamvm_core_word::RawWord;

#[test]
fn process_binary_and_ets_origin_alloc_categories_return_to_zero_on_drop() {
    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
    assert_eq!(Ets::live_bytes(), 0);

    {
        let mut owner = RegionOwner::with_capacity(64, 128);
        // `spare_young` is allocated lazily on the first collection (`P5`).
        assert_eq!(Processes::live_bytes(), (64 + 128) * 8);

        let dead_bin = owner.try_alloc_refc_bin(&[0xAA; 256]).unwrap();
        let live_bin = owner.try_alloc_refc_bin(&[0xBB; 512]).unwrap();
        let _ = dead_bin;
        assert_eq!(Binary::live_bytes(), 256 + 512);

        let mut roots = [live_bin];
        let stats = owner.collect_minor(&mut roots, None);
        assert_eq!(stats.swept_offheap_bins, 1);
        assert_eq!(Binary::live_bytes(), 512);

        let ets = EtsTable::new(EtsTableType::Set, 1).unwrap();
        let ets_base = Ets::live_bytes();
        assert!(ets_base > 0);

        let row = owner
            .try_alloc_tuple(&[RawWord::atom(7), RawWord::small(1234), roots[0]])
            .unwrap();
        ets.insert(&mut owner, row).unwrap();
        assert!(Ets::live_bytes() > ets_base);
        // Zero-copy `Arc<TrackedBinBox>` sharing into ETS does NOT duplicate the 512B binary!
        assert_eq!(Binary::live_bytes(), 512);

        let mut receiver = RegionOwner::with_capacity(32, 32);
        let copied = receiver.copy_term_from(&mut owner, roots[0]);
        let _ = copied;
        assert_eq!(Binary::live_bytes(), 512);
    }

    assert_eq!(Processes::live_bytes(), 0);
    assert_eq!(Binary::live_bytes(), 0);
    assert_eq!(Ets::live_bytes(), 0);
}
