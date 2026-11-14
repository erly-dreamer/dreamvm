//! Installed-provider census for the shared fixed-buffer and young writer.
#![cfg(feature = "collection-lease-observation")]
#![forbid(unsafe_code)]

use dreamvm_term::{
    BinaryBuilder, OwnedBitstringBytes, RegionSetCollectionKind, RegionSetGcScratch,
    RegionSetLiteralAreaFragmentSpan, RegionSetOwner, RegionSetSegmentState, VmIdentityDomain,
    VmIdentityRuntimeOwner,
};

#[global_allocator]
static ALLOCATOR: dreamvm_alloc::Allocator<std::alloc::System> = dreamvm_alloc::Allocator::system();

#[test]
fn fitting_borrowed_binary_builds_need_no_allocation_or_cold_seat() {
    let _observation = ALLOCATOR.observe_global().unwrap();
    let before = dreamvm_alloc::thread_allocations();
    let positive = std::hint::black_box(vec![7u8; 1024]);
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(positive);
    let mut direct = allocator_api2::vec::Vec::<u8, _>::new_in(dreamvm_alloc::capture_allocator());
    let before = dreamvm_alloc::thread_allocations();
    direct.try_reserve_exact(1024).unwrap();
    assert!(dreamvm_alloc::thread_allocations() > before);
    drop(direct);

    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
    let mut scratch = RegionSetGcScratch::default();
    let fragments: Box<[RegionSetLiteralAreaFragmentSpan]> = Box::new([]);
    owner
        .compact_stopped_roots_with_scratch(
            &lease,
            RegionSetCollectionKind::Full,
            &mut [],
            None,
            &fragments,
            None,
            |_| true,
            |_| 8192,
            &mut scratch,
        )
        .unwrap()
        .unwrap();
    let source = OwnedBitstringBytes::try_from_vec(vec![0xd6, 0xa8], 13).unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    let mut built = None;
    let mut observed = 0;
    for n in 0..1001 {
        let before = dreamvm_alloc::thread_allocations();
        let mut bytes = [0xff; 64];
        let mut builder = BinaryBuilder::try_with_borrowed_bit_capacity(&mut bytes, 21).unwrap();
        builder.push_selected_bytes(&[0x5a]).unwrap();
        builder.push_owned_bitstring(&source, None, 1).unwrap();
        let (word, report) = segment
            .with_young_cursor(|cursor| {
                cursor.alloc_heap_bitstring(builder.as_bytes(), builder.bit_len() as u64)
            })
            .unwrap()
            .unwrap();
        assert_eq!(report.allocation_words, 3);
        assert_eq!(report.physical_words, 4);
        assert_eq!(report.young_binary_words_added, 0);
        if n != 0 {
            observed += dreamvm_alloc::thread_allocations() - before;
        }
        built = Some(word);
    }
    assert_eq!(observed, 0);
    segment
        .with_term_ref(built.unwrap(), |term| {
            assert_eq!(term.bitstring_bit_len().unwrap(), Some(21));
            let mut source = term.prepare_binary_match_source().unwrap().unwrap();
            assert_eq!(source.get_unsigned_small_be(21), Some(0x5a_d6_a8 >> 3));
        })
        .unwrap();
}

#[test]
fn cursor_match_context_and_tail_keep_bits_and_source_through_collection() {
    let runtime = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
    let (_domain, lease) = runtime.claim_term_domain_owner().unwrap();
    for (bytes, bits, position, width, expected, later_width, later_expected) in [
        (vec![0xd6, 0xa8], 13, 4, 9, 0xd5, 8, 0xd5),
        (vec![0xa5; 257], 2056, 3, 8, 0x2d, 8, 0x5a),
    ] {
        let mut owner = RegionSetOwner::new_empty(&lease).unwrap();
        let mut scratch = RegionSetGcScratch::default();
        let fragments: Box<[RegionSetLiteralAreaFragmentSpan]> = Box::new([]);
        owner
            .compact_stopped_roots_with_scratch(
                &lease,
                RegionSetCollectionKind::Full,
                &mut [],
                None,
                &fragments,
                None,
                |_| true,
                |_| 4096,
                &mut scratch,
            )
            .unwrap()
            .unwrap();
        let mut state = RegionSetSegmentState::default();
        let mut segment = owner.open_segment(&mut state);
        assert!(segment.reserve_cold_slots(2).unwrap());
        let ((context, tail, later), _) = segment
            .with_young_cursor(|cursor| {
                let binary = cursor.alloc_heap_bitstring(&bytes, bits)?;
                let context = cursor.try_alloc_binary_match_context(binary)?.unwrap();
                assert!(
                    cursor
                        .with_term_ref(context, |term| term.set_binary_match_position(position))
                        .unwrap()
                        .unwrap()
                );
                let tail = cursor.try_alloc_binary_match_tail(context)?.unwrap();
                let later = cursor
                    .try_alloc_binary_match_tail_from_position(context, position + 1)?
                    .unwrap();
                assert_eq!(
                    cursor
                        .with_term_ref(context, |term| term.binary_match_position())
                        .unwrap()
                        .unwrap(),
                    Some(position)
                );
                Ok((context, tail, later))
            })
            .unwrap()
            .unwrap();
        let mut roots = [context, tail, later];
        for kind in [
            RegionSetCollectionKind::Minor,
            RegionSetCollectionKind::Full,
        ] {
            owner
                .compact_stopped_roots_with_scratch(
                    &lease,
                    kind,
                    &mut roots,
                    None,
                    &fragments,
                    None,
                    |_| true,
                    |_| 4096,
                    &mut scratch,
                )
                .unwrap()
                .unwrap();
            let segment = owner.open_segment(&mut state);
            segment
                .with_term_ref(roots[0], |term| {
                    assert_eq!(term.binary_match_position().unwrap(), Some(position));
                    assert!(!term.set_binary_match_position(bits + 1).unwrap());
                    assert_eq!(term.binary_match_position().unwrap(), Some(position));
                })
                .unwrap();
            segment
                .with_term_ref(roots[1], |term| {
                    assert!(!term.is_binary_match_context().unwrap());
                    assert_eq!(term.bitstring_bit_len().unwrap(), Some(bits - position));
                    let mut source = term.prepare_binary_match_source().unwrap().unwrap();
                    assert_eq!(source.get_unsigned_small_be(width), Some(expected));
                })
                .unwrap();
            segment
                .with_term_ref(roots[2], |term| {
                    assert_eq!(term.bitstring_bit_len().unwrap(), Some(bits - position - 1));
                    let mut source = term.prepare_binary_match_source().unwrap().unwrap();
                    assert_eq!(
                        source.get_unsigned_small_be(later_width),
                        Some(later_expected)
                    );
                })
                .unwrap();
        }
    }
}
