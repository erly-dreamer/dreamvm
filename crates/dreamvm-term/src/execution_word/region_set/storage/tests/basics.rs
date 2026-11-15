//! Basic owner construction and projection tests.

use super::*;

#[test]
fn private_map_start_uses_the_reserved_metadata_bit() {
    for shape in [DirectStartShape::Boxed, DirectStartShape::Cons] {
        for placement in [HeapObjectPlacement::Heap, HeapObjectPlacement::Fragment] {
            let start = DirectStartMetadata::private_map_allocation(shape, placement);
            assert_eq!(start.bits() & 0b1000, 0b1000);
            assert_eq!(DirectStartMetadata::from_bits(start.bits()), Ok(start));
        }
    }
    assert_eq!(
        DirectStartMetadata::from_bits(0b1100),
        Err(B5ProjectionRejection::InvalidCanonicalDescriptor)
    );
    assert_eq!(
        DirectStartMetadata::from_bits(0b1000),
        Err(B5ProjectionRejection::InvalidCanonicalDescriptor)
    );
}

#[test]
fn public_value_admission_rejects_a_private_map_allocation_start() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    owner
        .live_core_mut()
        .unwrap()
        .young
        .set_start(
            0,
            DirectStartMetadata::private_map_allocation(
                DirectStartShape::Boxed,
                HeapObjectPlacement::Heap,
            ),
        )
        .unwrap();

    assert!(
        owner
            .with_owner_term_ref(root, |term| term.class())
            .is_err()
    );
}

#[test]
fn selected_owned_magnitude_retry_retains_the_same_limb_allocation() {
    let mut session = SelectedTermBuildSession::new();
    let mut source = Vec::new();
    source.try_reserve_exact(2).unwrap();
    source.extend_from_slice(&[u64::MAX, 1]);
    let pointer = source.as_ptr();
    arm_exact_box_overcapacity_fault();
    let (source, refusal) = session
        .apply_owned_integer_magnitude(false, source)
        .unwrap_err();
    assert_eq!(refusal, RegionSetTermBuildRejection::Allocation);
    assert_eq!(source.as_ptr(), pointer);
    assert!(session.stack.is_empty());
    assert!(session.builder.nodes.is_empty());
    assert!(session.builder.values.is_empty());
    session
        .apply_owned_integer_magnitude(false, source)
        .unwrap();
    let TermBuildNode::BigInt { limbs, sign } = &session.builder.nodes[0] else {
        panic!("canonical magnitude lost its existing bigint representation");
    };
    assert_eq!(limbs.as_ptr(), pointer);
    assert_eq!(&**limbs, &[u64::MAX, 1]);
    assert_eq!(*sign, ResidentBigIntSign::Positive);
    assert_eq!(session.stack.len(), 1);
}

#[test]
fn selected_owned_magnitude_normalizes_small_and_rejects_trailing_zero() {
    let mut session = SelectedTermBuildSession::new();
    session
        .apply_owned_integer_magnitude(true, vec![5])
        .unwrap();
    assert!(matches!(
        session.builder.values[0],
        TermBuildValue::Small(-5)
    ));
    let (source, failure) = session
        .apply_owned_integer_magnitude(false, vec![1, 0])
        .unwrap_err();
    assert_eq!(source, [1, 0]);
    assert_eq!(failure, RegionSetTermBuildRejection::Capacity);
    assert_eq!(session.stack.len(), 1);
    assert_eq!(session.builder.values.len(), 1);
}

#[test]
fn lexical_cons_class_keeps_root_and_domain_rejections() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::execution(ExecutionWord::small(7).unwrap()),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Cons, DirectStartShape::Interior].into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Cons)
        .unwrap();
    let interior = owner
        .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Cons)
        .unwrap();
    let mut state = RegionSetSegmentState::default();
    {
        let segment = owner.open_segment(&mut state);
        assert_eq!(
            segment.owner_lexical_class(root),
            Ok(Ok(LexicalTermClass::ListCell))
        );
        for word in [root, interior] {
            assert_eq!(
                segment.owner_lexical_class(word),
                segment
                    .owner()
                    .with_owner_term_ref(word, |term| term.class())
            );
        }
    }
    drop(state);
    drop(domain);
    for word in [root, interior] {
        let expected = owner.with_owner_term_ref(word, |term| term.class());
        assert!(!matches!(expected, Ok(Ok(_))));
        assert_eq!(owner.owner_lexical_class(word), expected);
        let mut state = RegionSetSegmentState::default();
        assert_eq!(
            owner.open_segment(&mut state).owner_lexical_class(word),
            expected
        );
    }
}

#[test]
fn segment_rejects_geometry_without_a_domain_pin() {
    let domain = Domain::new();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let atom = crate::atom_registry::intern("segment_dead_domain_atom");
    let word = ExecutionWord::atom(atom.index()).unwrap();
    drop(domain);
    let expected = owner.owner_lexical_class(word);
    assert!(!matches!(expected, Ok(Ok(_))));
    let mut state = RegionSetSegmentState::default();
    let segment = owner.open_segment(&mut state);
    assert!(
        segment.qualified_core().is_none(),
        "qualification requires its actual domain pin"
    );
    assert_eq!(segment.owner_lexical_class(word), expected);
}

#[test]
fn lexical_class_preserves_tuple_validation_and_expired_domain_refusal() {
    fn old_exact_probe(
        term: RegionSetTermRef<'_>,
    ) -> Result<RegionSetExactProbe, RegionSetTermProjectionRejection> {
        if let Some(value) = term.as_small() {
            return Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Small(value),
            ));
        }
        if term.is_nil() {
            return Ok(RegionSetExactProbe::Immediate(RegionSetExactImmediate::Nil));
        }
        if let Some(atom) = term.as_atom()? {
            return Ok(RegionSetExactProbe::Immediate(
                RegionSetExactImmediate::Atom(atom),
            ));
        }
        term.class().map(RegionSetExactProbe::OtherClass)
    }

    let domain = Domain::new();
    let owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 1).unwrap(),
                    ObjectStorageWord::execution(nil_word()),
                ]
                .into_boxed_slice(),
                starts: vec![DirectStartShape::Boxed, DirectStartShape::Interior]
                    .into_boxed_slice(),
                capacity: 2,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let root = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.owner_lexical_class(root),
        owner.with_owner_term_ref(root, |term| term.class())
    );
    assert_eq!(
        owner
            .with_owner_term_ref(root, |term| term.class())
            .unwrap()
            .unwrap(),
        LexicalTermClass::Tuple { arity: 1 }
    );
    assert_eq!(
        owner.owner_lexical_small(root),
        owner.with_owner_term_ref(root, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(root),
        owner.with_owner_term_ref(root, old_exact_probe)
    );

    let small = ExecutionWord::small(27).unwrap();
    let nil = ExecutionWord::nil();
    for word in [small, nil] {
        assert_eq!(
            owner.owner_lexical_class(word),
            owner.with_owner_term_ref(word, |term| term.class())
        );
        assert_eq!(
            owner.owner_lexical_small(word),
            owner.with_owner_term_ref(word, |term| term.as_small())
        );
        assert_eq!(
            owner.owner_lexical_exact_probe(word),
            owner.with_owner_term_ref(word, old_exact_probe)
        );
    }

    let atom = crate::atom_registry::intern("lexical_class_scalar_probe_atom");
    let atom_word = ExecutionWord::atom(atom.index()).unwrap();
    assert_eq!(
        owner.owner_lexical_class(atom_word),
        owner.with_owner_term_ref(atom_word, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(atom_word),
        owner.with_owner_term_ref(atom_word, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(atom_word),
        owner.with_owner_term_ref(atom_word, old_exact_probe)
    );

    let unknown_atom = ExecutionWord::atom(crate::execution_word::MAX_ATOM_INDEX).unwrap();
    assert!(crate::atom_registry::resolve(crate::execution_word::MAX_ATOM_INDEX).is_none());
    assert_eq!(
        owner.owner_lexical_class(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(unknown_atom),
        owner.with_owner_term_ref(unknown_atom, old_exact_probe)
    );

    let non_value = ExecutionWord::non_value();
    assert_eq!(
        owner.owner_lexical_class(non_value),
        owner.with_owner_term_ref(non_value, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(non_value),
        owner.with_owner_term_ref(non_value, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(non_value),
        owner.with_owner_term_ref(non_value, old_exact_probe)
    );

    let interior = owner
        .direct_address_word_for_test(DirectSpace::Young, 1, DirectKind::Boxed)
        .unwrap();
    assert_eq!(
        owner.owner_lexical_class(interior),
        owner.with_owner_term_ref(interior, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(interior),
        owner.with_owner_term_ref(interior, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(interior),
        owner.with_owner_term_ref(interior, old_exact_probe)
    );

    owner.with_owner_term_read_loan(|loan| {
        for word in [
            root,
            small,
            nil,
            atom_word,
            unknown_atom,
            non_value,
            interior,
        ] {
            assert_eq!(
                loan.with_term_ref(word, old_exact_probe),
                owner.with_owner_term_ref(word, old_exact_probe)
            );
        }
        assert_eq!(
            loan.with_term_ref(root, old_exact_probe),
            owner.with_owner_term_ref(root, old_exact_probe)
        );
        assert_eq!(
            loan.with_term_ref_pair(root, small, |left, right| {
                (old_exact_probe(left), old_exact_probe(right))
            }),
            owner.with_owner_term_ref_pair(root, small, |left, right| {
                (old_exact_probe(left), old_exact_probe(right))
            })
        );
    });

    drop(domain);
    // Root storage is still present, but projection must reject its dead domain.
    assert_eq!(
        owner.owner_lexical_class(root),
        owner.with_owner_term_ref(root, |term| term.class())
    );
    assert_eq!(
        owner.owner_lexical_small(root),
        owner.with_owner_term_ref(root, |term| term.as_small())
    );
    assert_eq!(
        owner.owner_lexical_exact_probe(root),
        owner.with_owner_term_ref(root, old_exact_probe)
    );
    owner.with_owner_term_read_loan(|loan| {
        assert_eq!(
            loan.with_term_ref(root, old_exact_probe),
            owner.with_owner_term_ref(root, old_exact_probe)
        );
        assert_eq!(
            loan.with_term_ref(small, old_exact_probe),
            owner.with_owner_term_ref(small, old_exact_probe)
        );
    });
    for word in [small, nil, atom_word, unknown_atom] {
        assert_eq!(
            owner.owner_lexical_class(word),
            owner.with_owner_term_ref(word, |term| term.class())
        );
        assert_eq!(
            owner.owner_lexical_small(word),
            owner.with_owner_term_ref(word, |term| term.as_small())
        );
        assert_eq!(
            owner.owner_lexical_exact_probe(word),
            owner.with_owner_term_ref(word, old_exact_probe)
        );
    }
    owner.close();
}

#[test]
fn lazy_b5_validation_worklist_grows_within_original_bound() {
    let mut pending = BuildVec::new_in(capture_allocator());
    for index in 0..3 {
        push_b5_trace_work(
            &mut pending,
            3,
            (external_word(1), RelocationWordLocation::Root(index)),
        )
        .unwrap();
        assert_eq!(pending.len(), index + 1);
        assert!(pending.capacity() <= 3);
    }
    assert!(matches!(
        push_b5_trace_work(
            &mut pending,
            3,
            (external_word(1), RelocationWordLocation::Root(3))
        ),
        Err(B5RelocationRejection::TraversalBoundExceeded)
    ));
    assert_eq!(pending.len(), 3);
}

#[test]
fn b5_trace_worklist_skips_only_canonical_noop_words() {
    let mut pending = BuildVec::new_in(capture_allocator());
    let noops = [
        ExecutionWord::small(-1).unwrap(),
        ExecutionWord::atom(crate::execution_word::MAX_ATOM_INDEX).unwrap(),
        nil_word(),
        ExecutionWord::non_value(),
    ];
    for (index, word) in noops.into_iter().enumerate() {
        push_b5_trace_work(&mut pending, 8, (word, RelocationWordLocation::Root(index))).unwrap();
    }
    assert!(pending.is_empty());

    let invalid_atom = ExecutionWord::from_bits(
        ((u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1) << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Atom.bits(),
    );
    let invalid_special = ExecutionWord::from_bits(
        (6 << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Special.bits(),
    );
    let direct = ExecutionWord::direct_address(8, DirectKind::Cons).unwrap();
    let external = external_word(1);
    for (index, word) in [invalid_atom, invalid_special, direct, external]
        .into_iter()
        .enumerate()
    {
        push_b5_trace_work(
            &mut pending,
            8,
            (word, RelocationWordLocation::Root(index + noops.len())),
        )
        .unwrap();
    }
    assert_eq!(pending.len(), 4);
    assert_eq!(pending[0].0, invalid_atom);
    assert_eq!(pending[1].0, invalid_special);
    assert_eq!(pending[2].0, direct);
    assert_eq!(pending[3].0, external);
    assert_eq!(pending[0].1, RelocationWordLocation::Root(4));
    assert_eq!(pending[1].1, RelocationWordLocation::Root(5));
    assert_eq!(pending[2].1, RelocationWordLocation::Root(6));
    assert_eq!(pending[3].1, RelocationWordLocation::Root(7));
}

#[test]
fn b5_trace_skipping_noops_preserves_fifo_failure_order() {
    let domain = Domain::new();
    let owner = RegionSetOwner::build_empty(&domain.lease).unwrap();
    let source = LiveB5Source::open(&owner).unwrap();
    let invalid_atom = ExecutionWord::from_bits(
        ((u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1) << crate::execution_word::TAG_BITS)
            | crate::execution_word::ExecutionPrimaryTag::Atom.bits(),
    );
    let outside_direct =
        ExecutionWord::direct_address(8, DirectKind::Cons).expect("aligned address");
    let small = ExecutionWord::small(7).unwrap();

    assert!(matches!(
        trace_b5_reachability(&source, &[small, outside_direct, invalid_atom]),
        Err(B5RelocationRejection::DirectOutsideOwner {
            location: RelocationWordLocation::Root(1),
        })
    ));
    assert!(matches!(
        trace_b5_reachability(&source, &[small, invalid_atom, outside_direct]),
        Err(B5RelocationRejection::InvalidExecutionWord {
            location: RelocationWordLocation::Root(1),
            error: ExecutionWordError::AtomIndexOutOfRange(index),
        }) if index == u64::from(crate::execution_word::MAX_ATOM_INDEX) + 1
    ));
}

#[test]
fn resource_builder_reserve_failure_contains_panicking_final_owner() {
    reset_test_lifecycle();
    let resource_drops = Arc::new(AtomicUsize::new(0));
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let payload: Arc<dyn crate::ErasedResource> = Arc::new(TestResourcePayload {
        closed: AtomicBool::new(false),
        close_calls: Arc::new(AtomicUsize::new(0)),
        drops: Arc::clone(&resource_drops),
        panic_payload_drops: Some(Arc::clone(&panic_payload_drops)),
    });
    let resource = ResourceRef::from_erased(payload, "panicking-builder-resource");
    arm_term_builder_resource_reserve_fault();

    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        PreparedTermBuildPlan::build(0, move |builder, roots| {
            assert!(roots.is_empty());
            let value = builder.resource(resource)?;
            builder.select_result(value)
        })
    }));
    assert!(matches!(
        attempt,
        Ok(Err(RegionSetTermBuildRejection::Allocation))
    ));
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    assert_eq!(test_lifecycle().contained_resource_retirement_incidents, 1);
}

#[test]
fn small_binary_match_extraction_preserves_unaligned_bounds_and_fallback() {
    let make_source = || PreparedResidentBinaryMatchSource {
        root_alias_eligible: false,
        match_root_eligible: false,
        match_area_root: false,
        original_context_cursor: None,
        backing: PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(vec![
            0xff, 0x81, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef,
        ])),
        bit_len: 72,
        bit_position: 3,
        bit_end: 72,
    };
    for position in [0, 3, 8] {
        for bits in [0, 1, 7, 8, 16, 24, 32, 40, 48, 56, 59] {
            let mut source = make_source();
            assert!(source.set_bit_position(position));
            let expected = source.unsigned_at(position, bits, ResidentBinaryMatchFlags::default());
            let Some(PreparedResidentBinaryMatchValue::Small(value)) =
                source.get_integer(bits, ResidentBinaryMatchFlags::default())
            else {
                panic!("guaranteed fitting unsigned field must retain a scalar");
            };
            assert_eq!(NumBigInt::from(value), expected);
            assert_eq!(source.bit_position(), position + bits);
        }
    }
    for position in [0, 3, 8] {
        for (bits, flags) in [
            (60, ResidentBinaryMatchFlags::default()),
            (61, ResidentBinaryMatchFlags::default()),
            (64, ResidentBinaryMatchFlags::default()),
            (
                64,
                ResidentBinaryMatchFlags {
                    little: true,
                    ..Default::default()
                },
            ),
            (
                32,
                ResidentBinaryMatchFlags {
                    signed: true,
                    ..Default::default()
                },
            ),
            (
                32,
                ResidentBinaryMatchFlags {
                    little: true,
                    ..Default::default()
                },
            ),
            (
                32,
                ResidentBinaryMatchFlags {
                    native: true,
                    signed: true,
                    ..Default::default()
                },
            ),
        ] {
            let mut source = make_source();
            assert!(source.set_bit_position(position));
            let magnitude = source.unsigned_at(position, bits, flags);
            let expected = if flags.signed && magnitude.bit(bits - 1) {
                magnitude - (NumBigInt::from(1_u8) << usize::try_from(bits).unwrap())
            } else {
                magnitude
            };
            let actual = match source.get_integer(bits, flags) {
                Some(PreparedResidentBinaryMatchValue::Small(value)) => NumBigInt::from(value),
                Some(PreparedResidentBinaryMatchValue::BigInt(value)) => *value,
                _ => panic!("integer field must retain its decoded value"),
            };
            assert_eq!(actual, expected);
            assert_eq!(source.bit_position(), position + bits);
        }
    }
    let mut source = make_source();
    assert!(
        source
            .get_integer(70, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 3);
    assert!(source.set_bit_position(72));
    assert!(matches!(
        source.get_integer(0, ResidentBinaryMatchFlags::default()),
        Some(PreparedResidentBinaryMatchValue::Small(0))
    ));
    assert!(
        source
            .get_integer(8, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 72);

    let mut source = make_source();
    assert!(source.set_bit_position(0));
    let expected = source.unsigned_at(0, 70, ResidentBinaryMatchFlags::default());
    let actual = match source
        .get_integer(70, ResidentBinaryMatchFlags::default())
        .unwrap()
    {
        PreparedResidentBinaryMatchValue::Small(value) => NumBigInt::from(value),
        PreparedResidentBinaryMatchValue::BigInt(value) => *value,
        _ => panic!("wide integer must retain its decoded value"),
    };
    assert_eq!(actual, expected);
    assert_eq!(source.bit_position(), 70);
}

fn unaligned_binary_match_source(
    payload: &[u8],
    prefix_bits: u64,
) -> PreparedResidentBinaryMatchSource {
    let payload_bits = u64::try_from(payload.len()).unwrap() * 8;
    let bit_end = prefix_bits + payload_bits;
    let byte_len = usize::try_from(bit_end.div_ceil(8)).unwrap();
    let mut bytes = vec![0; byte_len];
    for bit in 0..payload_bits {
        let source_byte = payload[usize::try_from(bit / 8).unwrap()];
        let source_bit = (source_byte >> (7 - (bit % 8))) & 1;
        if source_bit != 0 {
            let target = prefix_bits + bit;
            bytes[usize::try_from(target / 8).unwrap()] |= 1 << (7 - (target % 8));
        }
    }
    PreparedResidentBinaryMatchSource {
        root_alias_eligible: false,
        match_root_eligible: false,
        match_area_root: false,
        original_context_cursor: None,
        backing: PreparedResidentBinaryMatchBacking::Inline(OwnedBinaryBytes::from_vec(bytes)),
        bit_len: bit_end,
        bit_position: prefix_bits,
        bit_end,
    }
}

fn match_integer_value(value: PreparedResidentBinaryMatchValue) -> NumBigInt {
    match value {
        PreparedResidentBinaryMatchValue::Small(value) => NumBigInt::from(value),
        PreparedResidentBinaryMatchValue::BigInt(value) => *value,
        _ => panic!("expected an integer match value"),
    }
}

fn leased_binary_match_source(
    bytes: Arc<[u8]>,
    backing_bit_start: u64,
    bit_len: u64,
) -> PreparedResidentBinaryMatchSource {
    let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::ordinary(bytes),
    )
    .unwrap_or_else(|_| panic!("test binary lease admission must succeed"));
    PreparedResidentBinaryMatchSource {
        root_alias_eligible: false,
        match_root_eligible: false,
        match_area_root: false,
        original_context_cursor: None,
        backing: PreparedResidentBinaryMatchBacking::Leased {
            descriptor: BinaryMatchLease::Owned(descriptor),
            bit_start: backing_bit_start,
        },
        bit_len,
        bit_position: 0,
        bit_end: bit_len,
    }
}

fn write_match_bits(bytes: &mut [u8], start: u64, width: u64, value: u128) {
    for offset in 0..width {
        let bit = ((value >> (width - offset - 1)) & 1) as u8;
        let target = start + offset;
        if bit != 0 {
            bytes[usize::try_from(target / 8).unwrap()] |= 1 << (7 - target % 8);
        }
    }
}

fn reader_resolved_little(flags: ResidentBinaryMatchFlags) -> bool {
    if flags.native {
        cfg!(target_endian = "little")
    } else {
        flags.little
    }
}

fn write_match_integer(
    bytes: &mut [u8],
    start: u64,
    width: u64,
    raw: u64,
    flags: ResidentBinaryMatchFlags,
) {
    let mask = if width >= 64 {
        u64::MAX
    } else {
        (1_u64 << width) - 1
    };
    let mut value = raw & mask;
    if reader_resolved_little(flags) && width >= 8 {
        let mut offset = 0;
        let mut remaining = width;
        while remaining >= 8 {
            write_match_bits(bytes, start + offset, 8, u128::from(value & 0xff));
            value >>= 8;
            offset += 8;
            remaining -= 8;
        }
        if remaining != 0 {
            write_match_bits(
                bytes,
                start + offset,
                remaining,
                u128::from(value & ((1_u64 << remaining) - 1)),
            );
        }
    } else {
        write_match_bits(bytes, start, width, u128::from(value));
    }
}

#[test]
fn fixed_width_binary_match_handles_leased_unaligned_windows_and_signed_extrema() {
    let mut bytes = vec![0; 80];
    let flags = ResidentBinaryMatchFlags {
        signed: true,
        little: true,
        ..Default::default()
    };
    // The lease begins at an unaligned bit and the selected field begins at
    // another source-relative unaligned offset.
    write_match_integer(&mut bytes, 3 + 2, 13, (-1234_i64) as u64, flags);
    let bytes: Arc<[u8]> = bytes.into();
    let mut source = leased_binary_match_source(bytes.clone(), 3, 20);
    assert!(source.set_bit_position(2));
    assert_eq!(
        match_integer_value(source.get_integer(13, flags).unwrap()),
        NumBigInt::from(-1234)
    );
    assert_eq!(source.bit_position(), 15);

    let mut truncated = leased_binary_match_source(bytes, 3, 14);
    assert!(truncated.set_bit_position(2));
    assert!(truncated.get_integer(13, flags).is_none());
    assert_eq!(truncated.bit_position(), 2);

    for (payload, expected) in [
        (vec![0x80, 0, 0, 0, 0, 0, 0, 0], i64::MIN),
        (
            vec![0x7f, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
            i64::MAX,
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        let value = source
            .get_integer(
                64,
                ResidentBinaryMatchFlags {
                    signed: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(matches!(value, PreparedResidentBinaryMatchValue::BigInt(_)));
        assert_eq!(match_integer_value(value), NumBigInt::from(expected));
        assert_eq!(source.bit_position(), 67);
    }
}

#[derive(Clone, Copy)]
enum BinaryReaderKind {
    Integer,
    Float,
    Utf8,
    Utf16,
    Utf32,
}

#[derive(Clone, Copy)]
struct BinaryReaderWorkload<'a> {
    name: &'a str,
    kind: BinaryReaderKind,
    bit_len: u64,
    flags: ResidentBinaryMatchFlags,
    skip: bool,
    backing_bit_start: u64,
}

impl<'a> BinaryReaderWorkload<'a> {
    fn named(name: &'a str) -> Option<Self> {
        let (kind, bit_len, flags, skip) = match name {
            "signed32" => (
                BinaryReaderKind::Integer,
                32,
                ResidentBinaryMatchFlags {
                    signed: true,
                    ..Default::default()
                },
                false,
            ),
            "little13" => (
                BinaryReaderKind::Integer,
                13,
                ResidentBinaryMatchFlags {
                    signed: true,
                    little: true,
                    ..Default::default()
                },
                false,
            ),
            "signed64" => (
                BinaryReaderKind::Integer,
                64,
                ResidentBinaryMatchFlags {
                    signed: true,
                    ..Default::default()
                },
                false,
            ),
            "float16" => (
                BinaryReaderKind::Float,
                16,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "float32" => (
                BinaryReaderKind::Float,
                32,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "float64" => (
                BinaryReaderKind::Float,
                64,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "utf8_get" => (
                BinaryReaderKind::Utf8,
                32,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "utf8_skip" => (
                BinaryReaderKind::Utf8,
                32,
                ResidentBinaryMatchFlags::default(),
                true,
            ),
            "utf16_get" => (
                BinaryReaderKind::Utf16,
                32,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "utf16_skip" => (
                BinaryReaderKind::Utf16,
                32,
                ResidentBinaryMatchFlags {
                    little: true,
                    ..Default::default()
                },
                true,
            ),
            "utf32_get" => (
                BinaryReaderKind::Utf32,
                32,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "utf32_skip" => (
                BinaryReaderKind::Utf32,
                32,
                ResidentBinaryMatchFlags {
                    little: true,
                    ..Default::default()
                },
                true,
            ),
            "aligned_unsigned" => (
                BinaryReaderKind::Integer,
                32,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            "wide80" => (
                BinaryReaderKind::Integer,
                80,
                ResidentBinaryMatchFlags::default(),
                false,
            ),
            _ => return None,
        };
        Some(Self {
            name,
            kind,
            bit_len,
            flags,
            skip,
            backing_bit_start: if name == "aligned_unsigned" { 0 } else { 3 },
        })
    }

    fn raw_value(self, slot: usize) -> u64 {
        match self.name {
            "signed32" => (i64::try_from(slot).unwrap() - 100_000) as u64,
            "little13" => (i64::try_from(slot).unwrap() * 31 % 8_191 - 4_096) as u64,
            "signed64" if slot.is_multiple_of(2) => i64::MIN.wrapping_add(slot as i64) as u64,
            "signed64" => i64::MAX.wrapping_sub(slot as i64) as u64,
            "float16" => 0x3c00,
            "float32" => 0x3f00_0000 + u64::try_from(slot).unwrap(),
            "float64" => 0x3fe0_0000_0000_0000 + u64::try_from(slot).unwrap(),
            "utf8_get" | "utf8_skip" | "utf16_get" | "utf16_skip" | "utf32_get" | "utf32_skip" => {
                0x1f600 + u64::try_from(slot % 64).unwrap()
            }
            "aligned_unsigned" => 0x0100_0000 + u64::try_from(slot).unwrap(),
            "wide80" => 0x0123_4567_89ab_c000 + u64::try_from(slot).unwrap(),
            _ => unreachable!(),
        }
    }
}

fn write_reader_scalar(bytes: &mut [u8], start: u64, workload: BinaryReaderWorkload<'_>, raw: u64) {
    match workload.kind {
        BinaryReaderKind::Integer | BinaryReaderKind::Float => {
            write_match_integer(bytes, start, workload.bit_len, raw, workload.flags);
        }
        BinaryReaderKind::Utf8 => {
            let scalar = char::from_u32(raw as u32).expect("test scalar must be valid");
            let mut encoded = [0; 4];
            let encoded = scalar.encode_utf8(&mut encoded).as_bytes();
            assert_eq!(encoded.len(), 4);
            for (index, byte) in encoded.iter().copied().enumerate() {
                write_match_bits(
                    bytes,
                    start + u64::try_from(index * 8).unwrap(),
                    8,
                    u128::from(byte),
                );
            }
        }
        BinaryReaderKind::Utf16 => {
            let scalar = char::from_u32(raw as u32).expect("test scalar must be valid");
            let mut units = [0_u16; 2];
            let units = scalar.encode_utf16(&mut units);
            assert_eq!(units.len(), 2);
            let mut offset = start;
            for unit in units.iter().copied() {
                let unit_bytes = if reader_resolved_little(workload.flags) {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                };
                for byte in unit_bytes {
                    write_match_bits(bytes, offset, 8, u128::from(byte));
                    offset += 8;
                }
            }
        }
        BinaryReaderKind::Utf32 => {
            let scalar = raw as u32;
            let encoded = if reader_resolved_little(workload.flags) {
                scalar.to_le_bytes()
            } else {
                scalar.to_be_bytes()
            };
            let mut offset = start;
            for byte in encoded {
                write_match_bits(bytes, offset, 8, u128::from(byte));
                offset += 8;
            }
        }
    }
}

fn reader_expected_integer(workload: BinaryReaderWorkload<'_>, raw: u64) -> i64 {
    if !workload.flags.signed {
        return raw as i64;
    }
    let mask = if workload.bit_len == 64 {
        u64::MAX
    } else {
        (1_u64 << workload.bit_len) - 1
    };
    let value = raw & mask;
    if workload.bit_len == 64 {
        value as i64
    } else {
        let sign = 1_u64 << (workload.bit_len - 1);
        ((value ^ sign) as i64) - sign as i64
    }
}

fn reader_expected_float(workload: BinaryReaderWorkload<'_>, raw: u64) -> f64 {
    match workload.bit_len {
        16 => {
            assert_eq!(raw, 0x3c00);
            1.0
        }
        32 => f32::from_bits(raw as u32) as f64,
        64 => f64::from_bits(raw),
        _ => unreachable!(),
    }
}

fn reader_checksum_entry(value: u64, cursor: u64, slot: usize) -> u64 {
    value
        .rotate_left(19)
        .wrapping_add(cursor.wrapping_mul(0x9e37_79b9_7f4a_7c15))
        .wrapping_add(u64::try_from(slot).unwrap())
}

fn reader_result_integer(value: PreparedResidentBinaryMatchValue) -> i64 {
    match value {
        PreparedResidentBinaryMatchValue::Small(value) => value,
        PreparedResidentBinaryMatchValue::BigInt(value) => {
            num_traits::ToPrimitive::to_i64(value.as_ref()).expect("workload integer fits i64")
        }
        _ => panic!("expected an integer reader result"),
    }
}

fn reader_result_float(value: PreparedResidentBinaryMatchValue) -> f64 {
    match value {
        PreparedResidentBinaryMatchValue::Float(value) => value,
        _ => panic!("expected a float reader result"),
    }
}

#[test]
#[ignore = "matched binary-reader workload for external fixed-counter runs"]
fn measure_resident_binary_reader() {
    const FIELD_COUNT: usize = 256;
    let case = std::env::var("DREAMVM_BINARY_READER_CASE").unwrap_or_else(|_| "signed32".into());
    let workload = BinaryReaderWorkload::named(&case).expect("unknown binary reader case");
    let repetitions = std::env::var("DREAMVM_BINARY_READER_REPS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(131_072);
    assert!(repetitions >= FIELD_COUNT);

    let values: Vec<_> = (0..FIELD_COUNT)
        .map(|slot| workload.raw_value(slot))
        .collect();
    let total_bits = workload.bit_len * u64::try_from(FIELD_COUNT).unwrap();
    let physical_bits = workload.backing_bit_start + total_bits;
    let byte_len = usize::try_from(physical_bits.div_ceil(8)).unwrap().max(80);
    let mut backing = vec![0; byte_len];
    for (slot, raw) in values.iter().copied().enumerate() {
        let start = workload.backing_bit_start + u64::try_from(slot).unwrap() * workload.bit_len;
        write_reader_scalar(&mut backing, start, workload, raw);
    }
    let backing: Arc<[u8]> = backing.into();

    let mut source = leased_binary_match_source(backing, workload.backing_bit_start, total_bits);
    let mut digest = 0_u64;
    for iteration in 0..repetitions {
        let slot = iteration % FIELD_COUNT;
        let start = u64::try_from(slot).unwrap() * workload.bit_len;
        assert!(source.set_bit_position(start));
        let result = match workload.kind {
            BinaryReaderKind::Integer => {
                if workload.skip {
                    unreachable!();
                }
                let value = std::hint::black_box(
                    source
                        .get_integer(workload.bit_len, workload.flags)
                        .expect("validated integer field remains readable"),
                );
                reader_result_integer(value) as u64
            }
            BinaryReaderKind::Float => {
                let value = std::hint::black_box(
                    source
                        .get_float(workload.bit_len, workload.flags)
                        .expect("validated float field remains readable"),
                );
                reader_result_float(value).to_bits()
            }
            BinaryReaderKind::Utf8 if workload.skip => u64::from(source.skip_utf8()),
            BinaryReaderKind::Utf8 => reader_result_integer(std::hint::black_box(
                source.get_utf8().expect("validated UTF-8 remains readable"),
            )) as u64,
            BinaryReaderKind::Utf16 if workload.skip => {
                u64::from(source.skip_utf16(workload.flags))
            }
            BinaryReaderKind::Utf16 => reader_result_integer(std::hint::black_box(
                source
                    .get_utf16(workload.flags)
                    .expect("validated UTF-16 remains readable"),
            )) as u64,
            BinaryReaderKind::Utf32 if workload.skip => {
                u64::from(source.skip_utf32(workload.flags))
            }
            BinaryReaderKind::Utf32 => reader_result_integer(std::hint::black_box(
                source
                    .get_utf32(workload.flags)
                    .expect("validated UTF-32 remains readable"),
            )) as u64,
        };
        digest = digest.wrapping_add(reader_checksum_entry(result, source.bit_position(), slot));
    }

    let mut expected_digest = 0_u64;
    for (slot, raw) in values.iter().copied().enumerate() {
        let occurrences = repetitions / FIELD_COUNT + usize::from(slot < repetitions % FIELD_COUNT);
        let cursor = u64::try_from(slot).unwrap() * workload.bit_len + workload.bit_len;
        let expected = if workload.skip {
            1
        } else {
            match workload.kind {
                BinaryReaderKind::Integer => reader_expected_integer(workload, raw) as u64,
                BinaryReaderKind::Float => reader_expected_float(workload, raw).to_bits(),
                BinaryReaderKind::Utf8 | BinaryReaderKind::Utf16 | BinaryReaderKind::Utf32 => raw,
            }
        };
        expected_digest = expected_digest.wrapping_add(
            reader_checksum_entry(expected, cursor, slot)
                .wrapping_mul(u64::try_from(occurrences).unwrap()),
        );
    }
    assert_eq!(digest, expected_digest);
    println!(
        "work_digest={}:{}:{digest:016x}",
        workload.name, repetitions
    );
}

#[test]
fn fixed_width_binary_match_reads_preserve_sign_endian_and_cursor_bounds() {
    for (payload, flags, expected) in [
        (
            vec![0x7f],
            ResidentBinaryMatchFlags {
                signed: true,
                ..Default::default()
            },
            127_i64,
        ),
        (
            vec![0xff],
            ResidentBinaryMatchFlags {
                signed: true,
                ..Default::default()
            },
            -1,
        ),
        (
            vec![0x80, 0x00],
            ResidentBinaryMatchFlags {
                signed: true,
                ..Default::default()
            },
            -32_768,
        ),
        (
            vec![0x00, 0x80],
            ResidentBinaryMatchFlags {
                signed: true,
                little: true,
                ..Default::default()
            },
            -32_768,
        ),
        (
            vec![0x00, 0x7f],
            ResidentBinaryMatchFlags {
                signed: true,
                little: true,
                ..Default::default()
            },
            32_512,
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        let value = source.get_integer(payload.len() as u64 * 8, flags).unwrap();
        assert_eq!(match_integer_value(value), NumBigInt::from(expected));
        assert_eq!(source.bit_position(), source.bit_end());
    }

    for (payload, flags, expected) in [
        (
            vec![0x00],
            ResidentBinaryMatchFlags {
                signed: true,
                ..Default::default()
            },
            0_i64,
        ),
        (
            vec![0xff],
            ResidentBinaryMatchFlags {
                signed: true,
                little: true,
                ..Default::default()
            },
            -1,
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        let value = source.get_integer(8, flags).unwrap();
        assert!(matches!(value, PreparedResidentBinaryMatchValue::Small(_)));
        assert_eq!(match_integer_value(value), NumBigInt::from(expected));
    }

    let mut source = unaligned_binary_match_source(&[0x00], 3);
    assert!(
        source
            .get_integer(9, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 3);
}

#[test]
fn fixed_width_binary_match_floats_decode_supported_sizes_and_reject_nonfinite_values() {
    let mut source = unaligned_binary_match_source(&[], 3);
    assert!(matches!(
        source.get_float(0, ResidentBinaryMatchFlags::default()),
        Some(PreparedResidentBinaryMatchValue::Float(0.0))
    ));
    assert_eq!(source.bit_position(), 3);

    for (payload, bit_len, flags, expected) in [
        (
            vec![0x3c, 0x00],
            16,
            ResidentBinaryMatchFlags::default(),
            1.0,
        ),
        (
            vec![0x00, 0x3c],
            16,
            ResidentBinaryMatchFlags {
                little: true,
                ..Default::default()
            },
            1.0,
        ),
        (
            vec![0x3f, 0x80, 0x00, 0x00],
            32,
            ResidentBinaryMatchFlags::default(),
            1.0,
        ),
        (
            vec![0x3f, 0xf0, 0, 0, 0, 0, 0, 0],
            64,
            ResidentBinaryMatchFlags::default(),
            1.0,
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        let Some(PreparedResidentBinaryMatchValue::Float(value)) = source.get_float(bit_len, flags)
        else {
            panic!("finite fixed-width float must decode");
        };
        assert_eq!(value, expected);
        assert_eq!(source.bit_position(), source.bit_end());
    }

    for (payload, bit_len) in [
        (vec![0x7c, 0x00], 16),
        (vec![0x7e, 0x00], 16),
        (vec![0x7f, 0x80, 0, 0], 32),
        (vec![0x7f, 0xf0, 0, 0, 0, 0, 0, 0], 64),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(
            source
                .get_float(bit_len, ResidentBinaryMatchFlags::default())
                .is_none()
        );
        assert_eq!(source.bit_position(), 3);
    }

    let mut source = unaligned_binary_match_source(&[0x3c], 3);
    assert!(
        source
            .get_float(16, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert!(
        source
            .get_float(12, ResidentBinaryMatchFlags::default())
            .is_none()
    );
    assert_eq!(source.bit_position(), 3);
}

#[test]
fn utf_match_get_and_skip_validate_before_advancing_unaligned_sources() {
    for (payload, expected) in [
        (vec![0x41], 0x41),
        (vec![0xe2, 0x82, 0xac], 0x20ac),
        (vec![0xf0, 0x9f, 0x98, 0x80], 0x1f600),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert_eq!(
            match_integer_value(source.get_utf8().unwrap()),
            NumBigInt::from(expected)
        );
        assert_eq!(source.bit_position(), 3 + payload.len() as u64 * 8);

        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(source.skip_utf8());
        assert_eq!(source.bit_position(), 3 + payload.len() as u64 * 8);
    }

    for payload in [
        vec![0x80],
        vec![0xc0, 0x80],
        vec![0xe0, 0x80, 0x80],
        vec![0xed, 0xa0, 0x80],
        vec![0xf4, 0x90, 0x80, 0x80],
        vec![0xf0, 0x9f, 0x98],
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(source.get_utf8().is_none());
        assert_eq!(source.bit_position(), 3);
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(!source.skip_utf8());
        assert_eq!(source.bit_position(), 3);
    }

    for (payload, flags) in [
        (
            vec![0xd8, 0x3d, 0xde, 0x00],
            ResidentBinaryMatchFlags::default(),
        ),
        (
            vec![0x3d, 0xd8, 0x00, 0xde],
            ResidentBinaryMatchFlags {
                little: true,
                ..Default::default()
            },
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert_eq!(
            match_integer_value(source.get_utf16(flags).unwrap()),
            NumBigInt::from(0x1f600_u32)
        );
        assert_eq!(source.bit_position(), 35);
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(source.skip_utf16(flags));
        assert_eq!(source.bit_position(), 35);
    }

    for payload in [vec![0xdc, 0x00], vec![0xd8, 0x00, 0x00, 0x41], vec![0xd8]] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(
            source
                .get_utf16(ResidentBinaryMatchFlags::default())
                .is_none()
        );
        assert_eq!(source.bit_position(), 3);
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(!source.skip_utf16(ResidentBinaryMatchFlags::default()));
        assert_eq!(source.bit_position(), 3);
    }

    for (payload, flags) in [
        (
            vec![0x00, 0x01, 0xf6, 0x00],
            ResidentBinaryMatchFlags::default(),
        ),
        (
            vec![0x00, 0xf6, 0x01, 0x00],
            ResidentBinaryMatchFlags {
                little: true,
                ..Default::default()
            },
        ),
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert_eq!(
            match_integer_value(source.get_utf32(flags).unwrap()),
            NumBigInt::from(0x1f600_u32)
        );
        assert_eq!(source.bit_position(), 35);
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(source.skip_utf32(flags));
        assert_eq!(source.bit_position(), 35);
    }

    for payload in [
        vec![0x00, 0x00, 0xd8, 0x00],
        vec![0x00, 0x11, 0x00, 0x00],
        vec![0x00, 0x00, 0x41],
    ] {
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(
            source
                .get_utf32(ResidentBinaryMatchFlags::default())
                .is_none()
        );
        assert_eq!(source.bit_position(), 3);
        let mut source = unaligned_binary_match_source(&payload, 3);
        assert!(!source.skip_utf32(ResidentBinaryMatchFlags::default()));
        assert_eq!(source.bit_position(), 3);
    }
}

#[test]
fn retained_binary_range_preserves_captured_backing_and_checked_copy_policy() {
    let bytes: Arc<[u8]> = (0_u8..160).collect::<Vec<_>>().into();
    let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::ordinary(bytes.clone()),
    )
    .unwrap_or_else(|_| panic!("shared binary owner admission must succeed"));
    let captured = RetainedBinaryRange::from_source(
        RetainedBinaryRangeOrigin::Source,
        PreparedResidentBinaryMatchSource {
            root_alias_eligible: false,
            match_root_eligible: false,
            match_area_root: false,
            original_context_cursor: None,
            backing: PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(descriptor),
                bit_start: 16,
            },
            bit_len: 32,
            bit_position: 0,
            bit_end: 32,
        },
    )
    .unwrap();
    drop(bytes);
    assert_eq!(captured.bytes(), &[2, 3, 4, 5]);
    assert!(captured.checked_byte_subrange(4, 1).is_none());
    assert!(captured.checked_byte_subrange(usize::MAX, 1).is_none());
    let checked = captured.checked_byte_subrange(1, 2).unwrap();
    assert_eq!(checked.bytes(), &[3, 4]);
    let driver = checked.checked_driver_byte_subrange(1, 1).unwrap();
    assert!(Arc::ptr_eq(&captured.source, &driver.source));
    assert_eq!(driver.bytes(), &[4]);
    assert!(matches!(
        driver.checked_driver_byte_subrange(1, 1),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    assert!(matches!(
        driver.checked_driver_byte_subrange(usize::MAX, 1),
        Err(RegionSetTermBuildRejection::Capacity)
    ));
    let empty = driver.checked_driver_byte_subrange(1, 0).unwrap();
    assert!(empty.bytes().is_empty());
    assert!(Arc::ptr_eq(&driver.source, &empty.source));
    let constructed = RetainedBinaryRange::try_from_shared_bytes(Arc::from([7_u8; 80])).unwrap();
    let small_parent = RetainedBinaryRange::try_from_shared_bytes(Arc::from(&b"etf"[..])).unwrap();
    let small_child = small_parent.checked_byte_subrange(1, 1).unwrap();
    assert_eq!(small_parent.bytes(), b"etf");
    assert_eq!(small_child.bytes(), b"t");
    assert!(small_parent.refc_info().is_none());
    assert!(
        RetainedBinaryRange::try_from_shared_bytes(Arc::from([]))
            .unwrap()
            .bytes()
            .is_empty()
    );
    assert!(matches!(
        small_parent.checked_driver_byte_subrange(0, 1),
        Err(RegionSetTermBuildRejection::InvalidBuiltTerm)
    ));
    let source_owners = Arc::strong_count(&driver.source);
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let whole = builder.retained_binary_range(&captured)?;
        let small = builder.retained_binary_range(&checked)?;
        let large = builder.retained_binary_range(&constructed)?;
        let constructed_small = builder.retained_binary_range(&small_child)?;
        let driver_window = builder.retained_binary_range(&driver)?;
        assert_eq!(Arc::strong_count(&driver.source), source_owners);
        let tuple = builder.tuple(&[whole, small, large, constructed_small, driver_window])?;
        builder.select_result(tuple)
    })
    .unwrap();
    drop(driver);
    drop(empty);
    drop(captured);
    drop(checked);
    drop(constructed);
    let TermBuildNode::Binary {
        bit_start,
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &semantic_graph(&plan).nodes[0]
    else {
        panic!("captured binary must retain its source");
    };
    assert_eq!(*bit_start, 16);
    assert_eq!(descriptor.owner.retained_byte_charge(), 160);
    assert_eq!(&descriptor.owner.accessible_bytes()[2..6], &[2, 3, 4, 5]);
    assert!(matches!(
        &semantic_graph(&plan).nodes[1],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Inline(_)),
            ..
        }
    ));
    assert!(matches!(
        &semantic_graph(&plan).nodes[2],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Leased(_)),
            ..
        }
    ));
    let TermBuildNode::Binary {
        payload: Some(TermBuildBinaryPayload::Inline(bytes)),
        ..
    } = &semantic_graph(&plan).nodes[3]
    else {
        panic!("constructed small subbinary must stay inline");
    };
    assert_eq!(bytes.bytes, b"t");
    let TermBuildNode::Binary {
        bit_start,
        bit_len,
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &semantic_graph(&plan).nodes[4]
    else {
        panic!("small driver window must retain its original lease");
    };
    assert_eq!((*bit_start, *bit_len), (32, 8));
    assert_eq!(descriptor.owner.retained_byte_charge(), 160);
    assert_eq!(descriptor.owner.accessible_bytes()[4], 4);
}

#[test]
fn retained_binary_range_keeps_small_native_source_until_plan_retirement() {
    let drops = Arc::new(AtomicUsize::new(0));
    let range = RetainedBinaryRange::try_from_native_resource(native_binary_lease(
        vec![41; 8],
        drops.clone(),
    ))
    .unwrap();
    assert!(range.native_resource_lease().is_some());
    let checked = range.checked_byte_subrange(0, 8).unwrap();
    assert!(checked.native_resource_lease().is_none());
    let driver = checked
        .checked_driver_byte_subrange(2, 3)
        .unwrap()
        .checked_driver_byte_subrange(1, 1)
        .unwrap();
    assert!(Arc::ptr_eq(&range.source, &driver.source));
    assert!(driver.native_resource_lease().is_some());
    let independent = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.retained_binary_range(&driver)?;
        builder.select_result(binary)
    })
    .unwrap();
    let TermBuildNode::Binary {
        bit_start,
        bit_len,
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &semantic_graph(&independent).nodes[0]
    else {
        panic!("driver destination keeps an independent native lease");
    };
    assert_eq!((*bit_start, *bit_len), (24, 8));
    assert_eq!(descriptor.owner.retained_byte_charge(), 8);
    assert!(descriptor.owner.read().native_resource_lease().is_some());
    let original = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.retained_binary_range(&range)?;
        let marker = builder.atom(Atom::known("ok"))?;
        let result = builder.tuple(&[binary, marker])?;
        builder.select_result(result)
    })
    .unwrap();
    let copied = PreparedTermBuildPlan::build(0, |builder, _| {
        let binary = builder.retained_binary_range(&checked)?;
        builder.select_result(binary)
    })
    .unwrap();
    drop(driver);
    drop(range);
    drop(checked);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    let source_pointer = match &semantic_graph(&original).nodes[0] {
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
            ..
        } => descriptor.owner.accessible_bytes().as_ptr(),
        _ => panic!("the original plan keeps its native source"),
    };
    let (original, rejection) = match original
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> {
                panic!("scratch refusal precedes atom resolution")
            },
            usize::MAX,
            1,
        ) {
        Ok(_) => panic!("overflowing transient scratch must refuse"),
        Err(failure) => failure,
    };
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::Allocation
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let (original, rejection) = match original
        .prepare_same_vm_process_term_build_with_transient_pins_recovering(
            |_| -> Result<AtomIndex, &'static str> { Err("atom refusal") },
            0,
            0,
        ) {
        Ok(_) => panic!("the atom resolver must refuse"),
        Err(failure) => failure,
    };
    assert!(matches!(
        rejection,
        TermBuildPlanPreparationRejection::AtomResolution("atom refusal")
    ));
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let TermBuildNode::Binary {
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &semantic_graph(&original).nodes[0]
    else {
        panic!("refusal returns the original native source");
    };
    assert_eq!(descriptor.owner.accessible_bytes().as_ptr(), source_pointer);
    assert_eq!(descriptor.owner.accessible_bytes(), &[41; 8]);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(original))).is_ok());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(independent);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(matches!(
        &semantic_graph(&copied).nodes[0],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Inline(_)),
            ..
        }
    ));
    drop(copied);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);

    let repacked_drops = Arc::new(AtomicUsize::new(0));
    let descriptor = ResidentBinaryLeaseDescriptor::try_from_storage(
        BinaryLeaseGeneration::Young,
        BinaryStorage::native_resource(native_binary_lease(
            vec![0xa5; 160],
            repacked_drops.clone(),
        )),
    )
    .unwrap_or_else(|_| panic!("native binary owner admission must succeed"));
    let unaligned = RetainedBinaryRange::from_source(
        RetainedBinaryRangeOrigin::Source,
        PreparedResidentBinaryMatchSource {
            root_alias_eligible: false,
            match_root_eligible: false,
            match_area_root: false,
            original_context_cursor: None,
            backing: PreparedResidentBinaryMatchBacking::Leased {
                descriptor: BinaryMatchLease::Owned(descriptor),
                bit_start: 3,
            },
            bit_len: 800,
            bit_position: 0,
            bit_end: 800,
        },
    )
    .unwrap();
    let large = unaligned.checked_byte_subrange(2, 80).unwrap();
    assert!(large.native_resource_lease().is_some());
    assert_eq!(large.refc_info().unwrap().size, 160);
    drop(unaligned);
    assert_eq!(repacked_drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    drop(large);
    assert_eq!(repacked_drops.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn collection_admission_unwind_retires_whole_owner_and_leaves_terminal_holder() {
    let domain = Domain::new();
    let panic_payload_drops = Arc::new(AtomicUsize::new(0));
    let (resource, _, resource_drops) = resource_fixture(Some(Arc::clone(&panic_payload_drops)));
    let mut owner = RegionSetOwner::build(&domain.lease, resource_only_input(resource, 1)).unwrap();
    let mut roots = [external_word(1)];
    let original_roots = roots;
    reset_test_lifecycle();
    let attempt = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        owner.compact_stopped_roots_with_collection_admission(
            &domain.lease,
            RegionSetCollectionKind::Full,
            &mut roots,
            None,
            |_| panic!("collection admission unwinds while the operation owns the heap"),
        )
    }));
    assert!(attempt.is_err());
    assert_eq!(roots, original_roots);
    assert!(matches!(
        owner.requested_bytes(),
        Err(B5ProjectionRejection::Closed)
    ));
    assert_eq!(resource_drops.load(Ordering::SeqCst), 1);
    assert_eq!(panic_payload_drops.load(Ordering::SeqCst), 0);
    let retired = test_lifecycle();
    assert_eq!(retired.deallocations, 1);
    assert_eq!(retired.drop_terminalizations, 1);
    // Published-owner retirement contains the resource panic through its
    // B5RetirementGuard. Resource death and forgotten panic payload prove that
    // path; the descriptor guard counter only observes prepublication Drop.
    drop(owner);
    assert_eq!(test_lifecycle(), retired);
}

#[test]
fn prepared_match_values_keep_cold_integers_out_of_scalar_storage() {
    assert!(std::mem::size_of::<PreparedResidentBinaryMatchValue>() <= 24);
    for position in [
        0,
        1,
        crate::execution_word::SMALL_MAX as u64,
        crate::execution_word::SMALL_MAX as u64 + 1,
        u64::MAX,
    ] {
        let value = PreparedResidentBinaryMatchValue::position(position);
        assert_eq!(
            matches!(value, PreparedResidentBinaryMatchValue::Small(_)),
            position <= crate::execution_word::SMALL_MAX as u64
        );
        assert_eq!(match_integer_value(value), NumBigInt::from(position));
    }
}

#[test]
fn qualified_core_reuses_qualification_and_invalidates_on_owner_mut() {
    let domain = Domain::new();
    let proof = execution_word_proof();
    let small_word = |v: i64| proof.small(v).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: direct_input_with_capacity(0, 16, DirectStartShape::Vacant),
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);
    assert!(segment.qualified_core().is_some());

    #[cfg(feature = "test-observability")]
    let before_openings = crate::storage_access_observation::snapshot().source_openings;

    let head = small_word(7);
    let cons = segment
        .try_alloc_cons_direct(head, nil_word())
        .unwrap()
        .expect("cons fits in 16-word young capacity");
    let tuple = segment
        .try_alloc_tuple_direct(&[small_word(11), cons])
        .unwrap()
        .expect("tuple fits in 16-word young capacity")
        .0;
    let updated = segment
        .try_alloc_tuple_update_direct(tuple, 2, &[(0, small_word(99))])
        .unwrap()
        .expect("tuple update fits in 16-word young capacity")
        .0;

    assert_eq!(
        segment.owner_lexical_class(updated).unwrap(),
        Ok(LexicalTermClass::Tuple { arity: 2 })
    );
    let mut elem0 = nil_word();
    assert!(
        segment
            .project_tuple_element_into(updated, 0, &mut elem0)
            .unwrap()
    );
    assert_eq!(elem0, small_word(99));

    let mut cursor = cons;
    let mut projected_head = nil_word();
    assert_eq!(
        segment
            .project_list_cell_into(&mut cursor, &mut projected_head)
            .unwrap(),
        RegionSetResidentListCell::Cons
    );
    assert_eq!(projected_head, head);
    assert_eq!(cursor, nil_word());

    #[cfg(feature = "test-observability")]
    {
        let after_in_place = crate::storage_access_observation::snapshot().source_openings;
        assert_eq!(
            after_in_place, before_openings,
            "in-place direct allocations and reads must reuse qualified_core without reopening"
        );
    }

    // Touching owner_mut invalidates the cached qualification bit so the next read re-qualifies.
    {
        let _guard = segment.owner_mut();
    }
    assert_eq!(
        segment.owner_lexical_class(tuple).unwrap(),
        Ok(LexicalTermClass::Tuple { arity: 2 })
    );

    #[cfg(feature = "test-observability")]
    {
        let after_owner_mut = crate::storage_access_observation::snapshot().source_openings;
        assert_eq!(after_owner_mut, before_openings + 1);
    }
}

#[test]
fn flat_map_lookup_immediates_and_tagged_tuple_helpers() {
    let domain = Domain::new();
    let proof = execution_word_proof();
    let small_word = |v: i64| proof.small(v).unwrap();
    let tag_word = proof.atom(7).unwrap();
    let key_a = small_word(10);
    let key_b = small_word(20);
    let key_missing = small_word(30);
    let val_a = small_word(101);
    let val_b = small_word(202);

    // Layout:
    // [0..3]: key tuple (2 words payload: key_a, key_b) -> total 3 words
    // [3..8]: FlatMap(count=2, keys=Direct(Boxed,0), vals=[val_a, val_b]) -> total 5 words
    // [8..11]: tagged tuple {tag, 42} -> total 3 words
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                    ObjectStorageWord::execution(key_a),
                    ObjectStorageWord::execution(key_b),
                    ObjectStorageWord::header(ObjectKind::FlatMap, 4).unwrap(),
                    ObjectStorageWord::from_raw(2),
                    ObjectStorageWord::execution(nil_word()),
                    ObjectStorageWord::execution(val_a),
                    ObjectStorageWord::execution(val_b),
                    ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                    ObjectStorageWord::execution(tag_word),
                    ObjectStorageWord::execution(small_word(42)),
                ]
                .into_boxed_slice(),
                starts: vec![
                    DirectStartShape::Boxed,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                    DirectStartShape::Boxed,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                    DirectStartShape::Boxed,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                ]
                .into_boxed_slice(),
                capacity: 16,
            },
            old: FreshDirectInput::empty(),
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let keys_tuple = owner
        .direct_execution_word_for_test(DirectSpace::Young, 0, DirectKind::Boxed)
        .unwrap();
    owner.live_core_mut().unwrap().young.words[5] = ObjectStorageWord::execution(keys_tuple);
    let flat_map = owner
        .direct_execution_word_for_test(DirectSpace::Young, 3, DirectKind::Boxed)
        .unwrap();
    let tagged_tuple = owner
        .direct_execution_word_for_test(DirectSpace::Young, 8, DirectKind::Boxed)
        .unwrap();

    let mut state = RegionSetSegmentState::default();
    let segment = owner.open_segment(&mut state);
    assert!(
        segment
            .is_tagged_tuple_word(tagged_tuple, 2, tag_word)
            .unwrap()
    );
    assert!(
        !segment
            .is_tagged_tuple_word(tagged_tuple, 3, tag_word)
            .unwrap()
    );
    assert!(
        !segment
            .is_tagged_tuple_word(tagged_tuple, 2, small_word(1))
            .unwrap()
    );
    assert!(
        !segment
            .is_tagged_tuple_word(tagged_tuple, 0, tag_word)
            .unwrap()
    );
    assert!(!segment.is_tagged_tuple_word(key_a, 2, tag_word).unwrap());

    let mut out = [nil_word(), nil_word()];
    assert_eq!(
        segment
            .flat_map_lookup_immediates(flat_map, &[key_b, key_a], Some(&mut out))
            .unwrap(),
        FlatMapImmediateLookup::Matched
    );
    assert_eq!(out, [val_b, val_a]);

    let sentinel = small_word(999);
    let mut untouched = [sentinel];
    assert_eq!(
        segment
            .flat_map_lookup_immediates(flat_map, &[key_missing], Some(&mut untouched))
            .unwrap(),
        FlatMapImmediateLookup::Absent { matched_prefix: 0 }
    );
    assert_eq!(untouched, [sentinel]);

    let mut partial = [sentinel, sentinel];
    assert_eq!(
        segment
            .flat_map_lookup_immediates(flat_map, &[key_a, key_missing], Some(&mut partial))
            .unwrap(),
        FlatMapImmediateLookup::Absent { matched_prefix: 1 }
    );
    assert_eq!(partial, [val_a, sentinel]);

    assert_eq!(
        segment
            .flat_map_lookup_immediates(flat_map, &[key_a], None)
            .unwrap(),
        FlatMapImmediateLookup::Matched
    );
    // Non-immediate key falls back cleanly instead of misreporting Absent.
    assert_eq!(
        segment
            .flat_map_lookup_immediates(flat_map, &[tagged_tuple], None)
            .unwrap(),
        FlatMapImmediateLookup::Fallback
    );
    assert_eq!(
        segment
            .flat_map_lookup_immediates(tagged_tuple, &[key_a], None)
            .unwrap(),
        FlatMapImmediateLookup::Fallback
    );
}

#[test]
fn cursor_free_direct_builders_handle_edge_cases() {
    let domain = Domain::new();
    let proof = execution_word_proof();
    let small_word = |v: i64| proof.small(v).unwrap();
    let mut owner = RegionSetOwner::build(
        &domain.lease,
        FreshB5Input {
            young: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                    ObjectStorageWord::execution(small_word(1)),
                    ObjectStorageWord::execution(small_word(2)),
                ]
                .into_boxed_slice(),
                starts: vec![
                    DirectStartShape::Boxed,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                ]
                .into_boxed_slice(),
                capacity: 6,
            },
            old: FreshDirectInput {
                words: vec![
                    ObjectStorageWord::header(ObjectKind::Tuple, 2).unwrap(),
                    ObjectStorageWord::execution(small_word(10)),
                    ObjectStorageWord::execution(small_word(20)),
                ]
                .into_boxed_slice(),
                starts: vec![
                    DirectStartShape::Boxed,
                    DirectStartShape::Interior,
                    DirectStartShape::Interior,
                ]
                .into_boxed_slice(),
                capacity: 12,
            },
            resident_descriptors: Box::new([]),
            descriptor_capacity: 0,
        },
    )
    .unwrap();
    let old_tuple = owner
        .direct_execution_word_for_test(DirectSpace::Old, 0, DirectKind::Boxed)
        .unwrap();
    let mut state = RegionSetSegmentState::default();
    let mut segment = owner.open_segment(&mut state);

    // Empty tuple requires zero young words and returns empty_tuple word.
    let (empty, empty_words) = segment.try_alloc_tuple_direct(&[]).unwrap().unwrap();
    assert_eq!(empty_words, 0);
    assert_eq!(
        segment.owner_lexical_class(empty).unwrap(),
        Ok(LexicalTermClass::Tuple { arity: 0 })
    );

    // Arity mismatch on update returns Ok(None) without consuming young capacity.
    assert_eq!(
        segment
            .try_alloc_tuple_update_direct(old_tuple, 3, &[(0, small_word(5))])
            .unwrap(),
        None
    );

    // Old-to-young tuple update consumes 3 words (remaining capacity = 0).
    let (updated, words) = segment
        .try_alloc_tuple_update_direct(old_tuple, 2, &[(1, small_word(99))])
        .unwrap()
        .expect("old-to-young tuple update fits in 3 remaining young words");
    assert_eq!(words, 3);

    let mut elem0 = nil_word();
    let mut elem1 = nil_word();
    assert!(
        segment
            .project_tuple_element_into(updated, 0, &mut elem0)
            .unwrap()
    );
    assert!(
        segment
            .project_tuple_element_into(updated, 1, &mut elem1)
            .unwrap()
    );
    assert_eq!(elem0, small_word(10));
    assert_eq!(elem1, small_word(99));

    // Remaining young capacity is now 0, so further direct builds return Ok(None).
    assert_eq!(
        segment
            .try_alloc_cons_direct(small_word(1), nil_word())
            .unwrap(),
        None
    );
    assert_eq!(
        segment.try_alloc_tuple_direct(&[small_word(1)]).unwrap(),
        None
    );
}
