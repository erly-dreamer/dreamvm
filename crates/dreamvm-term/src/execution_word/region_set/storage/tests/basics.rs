//! Basic owner construction and projection tests.

use super::*;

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
            hamt_descriptors: Box::new([]),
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
        (2 << crate::execution_word::TAG_BITS)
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
                Some(PreparedResidentBinaryMatchValue::Integer(value)) => value,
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
        PreparedResidentBinaryMatchValue::Integer(value) => value,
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
        PreparedResidentBinaryMatchValue::Integer(value) => value,
        _ => panic!("expected an integer match value"),
    }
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
        #[cfg(dreamvm_resident_binary_reader_candidate)]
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
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let whole = builder.retained_binary_range(&captured)?;
        let small = builder.retained_binary_range(&checked)?;
        let large = builder.retained_binary_range(&constructed)?;
        let constructed_small = builder.retained_binary_range(&small_child)?;
        let tuple = builder.tuple(&[whole, small, large, constructed_small])?;
        builder.select_result(tuple)
    })
    .unwrap();
    drop(captured);
    drop(checked);
    drop(constructed);
    let TermBuildNode::Binary {
        bit_start,
        payload: Some(TermBuildBinaryPayload::Leased(descriptor)),
        ..
    } = &plan.nodes[0]
    else {
        panic!("captured binary must retain its source");
    };
    assert_eq!(*bit_start, 16);
    assert_eq!(descriptor.owner.retained_byte_charge(), 160);
    assert_eq!(&descriptor.owner.accessible_bytes()[2..6], &[2, 3, 4, 5]);
    assert!(matches!(
        &plan.nodes[1],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Inline(_)),
            ..
        }
    ));
    assert!(matches!(
        &plan.nodes[2],
        TermBuildNode::Binary {
            payload: Some(TermBuildBinaryPayload::Leased(_)),
            ..
        }
    ));
    let TermBuildNode::Binary {
        payload: Some(TermBuildBinaryPayload::Inline(bytes)),
        ..
    } = &plan.nodes[3]
    else {
        panic!("constructed small subbinary must stay inline");
    };
    assert_eq!(bytes.bytes, b"t");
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
    drop(range);
    drop(checked);
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 0);
    let source_pointer = match &original.nodes[0] {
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
    } = &original.nodes[0]
    else {
        panic!("refusal returns the original native source");
    };
    assert_eq!(descriptor.owner.accessible_bytes().as_ptr(), source_pointer);
    assert_eq!(descriptor.owner.accessible_bytes(), &[41; 8]);
    assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(original))).is_ok());
    assert_eq!(drops.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(matches!(
        &copied.nodes[0],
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
