//! Resource and progress laws over the real resident reader and writer.

use super::*;
use crate::term_to_binary::test_resident as resident;

fn retained_coordinates(frames: &[Frame]) -> usize {
    frames
        .iter()
        .map(|frame| match frame {
            Frame::Value(_)
            | Frame::Tuple { .. }
            | Frame::BigInt { .. }
            | Frame::Binary { .. }
            | Frame::ListBegin { .. }
            | Frame::ListStream { .. }
            | Frame::ListEmit { .. } => 1,
            Frame::ListScan { .. } => 2,
            Frame::ListEnd { .. } => 0,
            Frame::Cold(cold) => match &cold[0] {
                ColdFrame::Fun { .. } | ColdFrame::Record { .. } => 1,
                ColdFrame::MapStream { pending, .. } => 1 + 2 * usize::from(pending.is_some()),
                ColdFrame::MapCollect { pairs, pending, .. } => {
                    1 + 2 * pairs.len() + 2 * usize::from(pending.is_some())
                }
                ColdFrame::Map { pairs, .. } => 2 * pairs.len(),
                // Collection already exposes the complete pair bank before sorting.
                ColdFrame::MapSort { .. } => 0,
            },
        })
        .sum()
}

fn map(width: usize) -> erly_etf::Term {
    use erly_etf::Term;
    Term::Map(
        (0..width)
            .map(|index| {
                let value = i32::try_from(index).unwrap();
                (
                    Term::Tuple(vec![
                        Term::Integer(value + 1000),
                        Term::Integer(value + 10000),
                    ]),
                    Term::Tuple(vec![
                        Term::Integer(value + 20000),
                        Term::Integer(value + 30000),
                    ]),
                )
            })
            .collect(),
    )
}

fn coordinate_high_water(width: usize, size_only: bool, deterministic: bool, iovec: bool) -> usize {
    let value = map(width);
    let expected = erly_etf::encode_with_prefix(&value).len();
    let resident = resident::Resident::new(&[value]);
    resident
        .owner
        .with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                let options = dreamvm_etf::SelectedEtfEncodeOptions::otp_default();
                let mut stream = if size_only {
                    SelectedEtfEncodeStream::new_external_size(options)
                } else if iovec {
                    SelectedEtfEncodeStream::new_iovec(options, usize::MAX)
                } else {
                    SelectedEtfEncodeStream::new(options, usize::MAX)
                };
                let mut frames = vec![Frame::Value(source)];
                let mut scattered = Vec::new();
                let mut units = i64::MAX;
                let mut peak = 0;
                loop {
                    peak = peak.max(retained_coordinates(&frames));
                    match advance(
                        reader,
                        &mut stream,
                        &mut frames,
                        &mut scattered,
                        size_only,
                        deterministic,
                        &mut units,
                    )
                    .unwrap()
                    {
                        SelectedEtfEncodeAdvance::Advanced => {}
                        SelectedEtfEncodeAdvance::Complete => break,
                        _ => panic!("admitted scalar map must complete"),
                    }
                }
                assert!(scattered.is_empty());
                if size_only {
                    assert_eq!(stream.finish_external_size().unwrap(), expected);
                } else {
                    let mut finish = stream.finish_in_place().unwrap();
                    loop {
                        if let (Some(output), _) = finish.resume_in_place(usize::MAX).unwrap() {
                            assert_eq!(output.wire_len(), expected);
                            break;
                        }
                    }
                }
                peak
            })
            .unwrap()
        })
        .unwrap()
}

#[test]
fn ordinary_and_size_map_coordinates_do_not_scale_with_cardinality() {
    for (size_only, deterministic, iovec) in [
        (false, false, false),
        (false, false, true),
        (true, true, false),
    ] {
        let small = coordinate_high_water(64, size_only, deterministic, iovec);
        let large = coordinate_high_water(4096, size_only, deterministic, iovec);
        assert_eq!(
            small, large,
            "retained coordinates follow nesting, not map width"
        );
        assert!(large <= 8, "one active pair plus the nested tuple walk");
    }
    assert!(
        coordinate_high_water(64, false, true, false) >= 128,
        "deterministic sorting positively observes its required pair bank"
    );
}

#[test]
fn refused_map_cursor_retries_without_consuming_source_or_header() {
    use erly_etf::Term;

    let value = Term::Map(vec![(Term::SmallInteger(1), Term::SmallInteger(2))]);
    let expected = erly_etf::encode_with_prefix(&value);
    for deterministic in [false, true] {
        let resident = resident::Resident::new(std::slice::from_ref(&value));
        resident
            .owner
            .with_term_ref(&resident.lease, resident.words[0], |term| {
                term.with_etf_encode_reader(|reader, source| {
                    let mut stream = SelectedEtfEncodeStream::new(
                        dreamvm_etf::SelectedEtfEncodeOptions::otp_default(),
                        usize::MAX,
                    );
                    let mut frames = vec![Frame::Value(source)];
                    let mut scattered = Vec::new();
                    let mut units = i64::MAX;
                    REFUSE_MAP_CURSOR.with(|refuse| refuse.set(true));
                    assert!(matches!(
                        advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            deterministic,
                            &mut units
                        )
                        .unwrap(),
                        SelectedEtfEncodeAdvance::Retry
                    ));
                    assert!(matches!(frames.as_slice(), [Frame::Value(_)]));
                    assert_eq!(units, i64::MAX);
                    loop {
                        match advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            deterministic,
                            &mut units,
                        )
                        .unwrap()
                        {
                            SelectedEtfEncodeAdvance::Advanced => {}
                            SelectedEtfEncodeAdvance::Complete => break,
                            _ => panic!("the retained map completes after admission"),
                        }
                    }
                    assert!(scattered.is_empty());
                    let mut finish = stream.finish_in_place().unwrap();
                    let output = loop {
                        if let (Some(output), _) = finish.resume_in_place(usize::MAX).unwrap() {
                            break output;
                        }
                    };
                    let (bytes, _, _) = output.into_buffered_iovec_parts();
                    let dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) = bytes else {
                        panic!("ordinary encoding retains its contiguous buffer");
                    };
                    assert_eq!(bytes, expected);
                })
                .unwrap()
            })
            .unwrap();
    }
}

#[test]
fn streamed_map_rejects_missing_and_extra_provider_pairs() {
    let resident = resident::Resident::new(&[map(2)]);
    resident
        .owner
        .with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                for remaining in [1, 3] {
                    let mut stream = SelectedEtfEncodeStream::new(
                        dreamvm_etf::SelectedEtfEncodeOptions::otp_default(),
                        usize::MAX,
                    );
                    stream.push(Event::BeginMap { pair_count: 2 }).unwrap();
                    let mut frames = vec![Frame::Cold(
                        try_cold(ColdFrame::MapStream {
                            source: source.try_clone().unwrap(),
                            cursor: try_map_cursor().unwrap(),
                            remaining,
                            pending: None,
                        })
                        .unwrap(),
                    )];
                    let mut scattered = Vec::new();
                    let mut units = i64::MAX;
                    loop {
                        match advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            false,
                            &mut units,
                        ) {
                            Ok(SelectedEtfEncodeAdvance::Advanced) => {}
                            Err(YieldingResumeFailure::Projection) => break,
                            _ => panic!("mismatched cardinality must refuse before map completion"),
                        }
                    }
                }
            })
            .unwrap()
        })
        .unwrap();
}

#[test]
fn map_bitmap_trap_retains_exact_entry_debit() {
    for size_only in [false, true] {
        let mut internal = 1;
        let mut units = 1;
        assert!(!pay_map_internal(&mut internal, size_only, &mut units));
        assert_eq!(internal, usize::from(size_only));
        units = 32;
        assert!(pay_map_internal(&mut internal, size_only, &mut units));
        assert_eq!(internal, 0);
        assert_eq!(units, 32 - i64::from(size_only));
    }
}

#[test]
fn list_scan_keeps_string_limit_and_prefix_debit() {
    use erly_etf::Term;

    for (length, expected_bytes, expected_debit) in
        [(65_535, true, 65_535), (65_536, false, 32_768)]
    {
        let list = Term::List {
            elements: vec![Term::SmallInteger(42); length],
            tail: Box::new(Term::Nil),
        };
        let expected = erly_etf::encode_with_prefix(&list);
        let resident = resident::Resident::new(&[list]);
        resident
            .owner
            .with_term_ref(&resident.lease, resident.words[0], |term| {
                term.with_etf_encode_reader(|reader, source| {
                    let mut stream = SelectedEtfEncodeStream::new(
                        dreamvm_etf::SelectedEtfEncodeOptions::otp_default(),
                        usize::MAX,
                    );
                    let mut frames = vec![Frame::Value(source)];
                    let mut scattered = Vec::new();
                    let mut units = 100_000;
                    for _ in 0..=length {
                        assert!(matches!(
                            advance(
                                reader,
                                &mut stream,
                                &mut frames,
                                &mut scattered,
                                false,
                                false,
                                &mut units
                            )
                            .unwrap(),
                            SelectedEtfEncodeAdvance::Advanced
                        ));
                    }
                    if expected_bytes {
                        assert!(
                            matches!(frames.as_slice(), [Frame::ListScan { count, prefix, .. }]
                            if *count as usize == length && *prefix as usize == length)
                        );
                    } else {
                        assert!(
                            matches!(frames.as_slice(), [Frame::ListBegin { prefix, .. }]
                            if *prefix as usize == length)
                        );
                    }
                    assert!(matches!(
                        advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            false,
                            &mut units
                        )
                        .unwrap(),
                        SelectedEtfEncodeAdvance::Advanced
                    ));
                    if expected_bytes {
                        assert!(
                            matches!(frames.as_slice(), [Frame::ListEmit { remaining, .. }]
                            if *remaining == length)
                        );
                    } else {
                        assert!(matches!(
                            frames.as_slice(),
                            [Frame::ListStream { count: 0, .. }]
                        ));
                    }
                    assert_eq!(units, 100_000 - expected_debit);
                    loop {
                        match advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            false,
                            &mut units,
                        )
                        .unwrap()
                        {
                            SelectedEtfEncodeAdvance::Advanced => {}
                            SelectedEtfEncodeAdvance::Complete => break,
                            _ => panic!("admitted list must complete"),
                        }
                    }
                    let mut finish = stream.finish_in_place().unwrap();
                    let output = loop {
                        if let (Some(output), _) = finish.resume_in_place(usize::MAX).unwrap() {
                            break output;
                        }
                    };
                    let (bytes, _, _) = output.into_buffered_iovec_parts();
                    let dreamvm_etf::SelectedEtfEncodedBytes::Buffer(bytes) = bytes else {
                        panic!("ordinary encoding retains its contiguous buffer");
                    };
                    assert_eq!(bytes, expected);
                })
                .unwrap()
            })
            .unwrap();
    }
}

#[test]
fn synchronous_encoder_obeys_allowance_and_reuses_source_after_refusal() {
    use dreamvm_etf::{MinorVersion, SelectedEtfCompression, SelectedEtfEncodeOptions};
    use erly_etf::Term;

    for value in [
        Term::List {
            elements: vec![
                Term::SmallInteger(42),
                Term::SmallInteger(42),
                Term::Integer(256),
                Term::SmallInteger(99),
            ],
            tail: Box::new(Term::Nil),
        },
        Term::Tuple(vec![Term::SmallInteger(42), Term::SmallInteger(7)]),
        Term::Tuple(vec![
            Term::Binary(vec![17; 8192]),
            Term::Tuple(vec![Term::Integer(1000); 40]),
        ]),
    ] {
        let resident = resident::Resident::new(std::slice::from_ref(&value));
        resident
            .owner
            .with_term_ref(&resident.lease, resident.words[0], |term| {
                term.with_etf_encode_reader(|reader, source| {
                    let options = || SelectedEtfEncodeOptions::otp_default();
                    assert!(
                        synchronous(
                            reader,
                            source.try_clone().unwrap(),
                            options(),
                            options(),
                            false,
                            1
                        )
                        .is_none()
                    );
                    let (bytes, reductions) = synchronous(
                        reader,
                        source.try_clone().unwrap(),
                        options(),
                        options(),
                        false,
                        4000,
                    )
                    .expect("the fitting producer completes without the continuation");
                    // The independent format decoder verifies the complete tree.
                    assert_eq!(erly_etf::decode_with_prefix(&bytes).unwrap(), value);
                    assert!((2..=4000).contains(&reductions));
                    if bytes.len() <= 64 {
                        assert_eq!(
                            reductions, 2,
                            "OTP's small result has a fixed completion fee"
                        );
                    }
                    for local in [false, true] {
                        let options = || {
                            SelectedEtfEncodeOptions::new(
                                MinorVersion::V2,
                                false,
                                local.then(|| reader.etf_encode_identity_domain().unwrap()),
                                SelectedEtfCompression::Level(6),
                            )
                            .unwrap()
                        };
                        let (bytes, reductions) = synchronous(
                            reader,
                            source.try_clone().unwrap(),
                            options(),
                            options(),
                            false,
                            4000,
                        )
                        .expect("fitting compressed and LOCAL producers use the same finalizer");
                        assert!(!bytes.is_empty());
                        assert!((2..=4000).contains(&reductions));
                    }
                })
                .unwrap()
            })
            .unwrap();
    }

    let value = map(2);
    let resident = resident::Resident::new(&[value]);
    resident
        .owner
        .with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                let options = || SelectedEtfEncodeOptions::otp_default();
                REFUSE_MAP_CURSOR.with(|refuse| refuse.set(true));
                assert!(
                    synchronous(
                        reader,
                        source.try_clone().unwrap(),
                        options(),
                        options(),
                        false,
                        4000
                    )
                    .is_none()
                );
                assert!(synchronous(reader, source, options(), options(), false, 4000).is_some());
            })
            .unwrap()
        })
        .unwrap();
}

#[test]
fn batched_list_and_tuple_encode_preserves_units_and_output_across_traps() {
    use dreamvm_etf::{SelectedEtfEncodeOptions, SelectedEtfEncodeStream, SelectedEtfEncodedBytes};
    use erly_etf::Term;

    let mut elements = Vec::with_capacity(80);
    for i in 0..80_i32 {
        let cube = i * i * i;
        let cube_term = u8::try_from(cube).map_or(Term::Integer(cube), Term::SmallInteger);
        elements.push(Term::Tuple(vec![
            Term::Integer(1000 + i),
            Term::Binary(vec![(i & 0xff) as u8; 16]),
            Term::Atom(erly_symbols::Atom::known("ok")),
            Term::Nil,
            Term::Float(erly_etf::EtfFloat::try_from(f64::from(i) * 0.5).unwrap()),
            cube_term,
        ]));
    }
    let value = Term::List {
        elements,
        tail: Box::new(Term::SmallInteger(7)),
    };
    let resident = resident::Resident::new(std::slice::from_ref(&value));
    resident
        .owner
        .with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                let options = || SelectedEtfEncodeOptions::otp_default();
                let (sync_bytes, sync_red) = synchronous(
                    reader,
                    source.try_clone().unwrap(),
                    options(),
                    options(),
                    false,
                    4000,
                )
                .unwrap();
                assert_eq!(erly_etf::decode_with_prefix(&sync_bytes).unwrap(), value);

                // Drive the same traversal with 5-unit slices to exercise trap/resume
                // transitions across batched ListStream and Tuple steps.
                let mut stream = SelectedEtfEncodeStream::new(options(), sync_bytes.len());
                let mut frames = vec![Frame::Value(source)];
                let mut scattered = Vec::new();
                let mut entry_paid = false;
                let mut total_units = 0_i64;
                loop {
                    let mut units = 5_i64;
                    let mut trapped = false;
                    loop {
                        let before = units;
                        if !admit_entry(&frames, false, &mut entry_paid, &mut units) {
                            total_units += before - units;
                            trapped = true;
                            break;
                        }
                        match advance(
                            reader,
                            &mut stream,
                            &mut frames,
                            &mut scattered,
                            false,
                            false,
                            &mut units,
                        )
                        .unwrap()
                        {
                            SelectedEtfEncodeAdvance::Advanced => {
                                total_units += before - units;
                                if units <= 0 {
                                    trapped = true;
                                    break;
                                }
                            }
                            SelectedEtfEncodeAdvance::Trapped => {
                                total_units += before - units;
                                trapped = true;
                                break;
                            }
                            SelectedEtfEncodeAdvance::Complete => {
                                total_units += before - units;
                                break;
                            }
                            _ => panic!("unexpected advance outcome"),
                        }
                    }
                    if !trapped {
                        break;
                    }
                }
                let mut finish = stream.finish().unwrap();
                let encoded = loop {
                    if let (Some(encoded), _) = finish.resume_in_place(usize::MAX).unwrap() {
                        break encoded;
                    }
                };
                let (bytes, _, segments) = encoded.into_buffered_iovec_parts();
                assert!(segments.is_empty());
                let SelectedEtfEncodedBytes::Buffer(stepped_bytes) = bytes else {
                    panic!("expected single buffer");
                };
                assert_eq!(stepped_bytes, sync_bytes);
                assert!(sync_red > 2);
                assert!(total_units > 80 * 7);
            })
            .unwrap()
        })
        .unwrap();
}

#[test]
fn term_to_binary_medium_list_uses_one_synchronous_budget() {
    use dreamvm_etf::SelectedEtfEncodeOptions;
    use erly_etf::Term;

    let value = Term::List {
        elements: (0..4000).map(|n| Term::Integer(n + 256)).collect(),
        tail: Box::new(Term::Nil),
    };
    let resident = resident::Resident::new(std::slice::from_ref(&value));
    resident
        .owner
        .with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                let options = SelectedEtfEncodeOptions::otp_default;
                assert!(
                    synchronous_bounded(
                        reader,
                        source.try_clone().unwrap(),
                        options(),
                        options(),
                        false,
                        4000,
                        256
                    )
                    .is_none()
                );
                for remaining in [4, 7, 8] {
                    assert!(
                        synchronous_bounded(
                            reader,
                            source.try_clone().unwrap(),
                            options(),
                            options(),
                            false,
                            remaining,
                            65_536
                        )
                        .is_none()
                    );
                }
                let (bytes, reductions) =
                    synchronous_bounded(reader, source, options(), options(), false, 4000, 65_536)
                        .expect("medium list fits the ordinary synchronous allowance");
                assert_eq!(erly_etf::decode_with_prefix(&bytes).unwrap(), value);
                assert!((2..=2049).contains(&reductions));
            })
            .unwrap();
        })
        .unwrap();
}

#[test]
fn single_pass_matches_two_pass_bytes_reductions_and_refusals() {
    use dreamvm_etf::{MinorVersion, SelectedEtfCompression, SelectedEtfEncodeOptions};
    use erly_etf::{BitBinary, Term};
    use erly_symbols::Atom;

    let list = |elements, tail| Term::List {
        elements,
        tail: Box::new(tail),
    };
    let mut values = vec![
        Term::Nil,
        Term::SmallInteger(7),
        Term::Tuple(vec![Term::SmallInteger(1); 31]),
        Term::Tuple(vec![Term::SmallInteger(1); 32]),
        list(vec![Term::SmallInteger(65); 17], Term::Nil),
        list(vec![Term::SmallInteger(65); 62], Term::Nil),
        list(vec![Term::SmallInteger(65); 257], Term::Nil),
        list(vec![Term::Integer(1000); 75], Term::Nil),
        list(vec![Term::SmallInteger(65); 7], Term::Integer(1000)),
        list(vec![Term::SmallInteger(65), Term::Integer(1000)], Term::Nil),
        Term::Tuple(vec![Term::Binary(vec![9; 8192]), Term::Integer(1000)]),
        Term::Binary(vec![9; 58]),
        Term::Binary(vec![9; 59]),
        Term::Binary(vec![9; 63]),
        Term::Binary(vec![9; 8192]),
        Term::BitBinary(BitBinary::new(vec![0xa8; 75], 5).unwrap()),
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0xa7; 33],
        }),
        map(3),
        map(100),
        Term::new_fun(erly_etf::NewFun {
            size: 0,
            arity: 1,
            uniq: [7; 16],
            index: 11,
            module: Atom::known("single_pass_fun"),
            old_index: 13,
            old_uniq: 17,
            pid: erly_symbols::Pid::new(Atom::known("creator@single_pass.test"), 1, 0, 0),
            free_vars: vec![list(vec![Term::Integer(1000); 40], Term::Nil)],
        }),
        Term::native_record(erly_etf::NativeRecord {
            module: Atom::known("single_pass_record"),
            name: Atom::known("row"),
            is_exported: true,
            fields: vec![
                (Atom::known("a"), Term::Integer(1000)),
                (Atom::known("b"), Term::Binary(vec![3; 70])),
            ],
        }),
    ];
    for digits in [248, 249, 255, 256, 508, 509, 510, 511, 512] {
        values.push(Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Negative,
            digits: vec![0xa7; digits],
        }));
    }
    values.push(Term::Tuple(vec![
        Term::Binary(vec![3; 246]),
        Term::BigInt(erly_etf::BigInt {
            sign: erly_etf::Sign::Positive,
            digits: vec![0xa7; 255],
        }),
    ]));
    values.push(list(
        (0..7000)
            .map(|n| Term::Tuple(vec![Term::Integer(n + 256), Term::Binary(vec![7; 16])]))
            .collect(),
        Term::Nil,
    ));
    for (case, value) in values.iter().enumerate() {
        let resident = resident::Resident::new(std::slice::from_ref(value));
        resident.owner.with_term_ref(&resident.lease, resident.words[0], |term| {
            term.with_etf_encode_reader(|reader, source| {
                for deterministic in [false, true] {
                    for minor in [MinorVersion::V0, MinorVersion::V2] {
                        let options = || SelectedEtfEncodeOptions::new(minor, deterministic, None, SelectedEtfCompression::Disabled).unwrap();
                        if deterministic && matches!(value, Term::Map(pairs) if pairs.len() > 16) {
                            // sort::MapSort includes the actual pair allocation
                            // address in each partition pivot. Separate reference
                            // invocations can therefore bill different work even
                            // with identical inputs. Prove this frame declines
                            // single emission, then compare its canonical bytes.
                            assert!(matches!(
                                synchronous_single_pass(reader, source.try_clone().unwrap(), options(), true, 4000, 65_536),
                                Some(SinglePass::Reference)
                            ));
                            let (actual, _) = synchronous_bounded(reader, source.try_clone().unwrap(), options(), options(), true, 4000, 65_536).unwrap();
                            let (expected, _) = synchronous_two_pass(reader, source.try_clone().unwrap(), options(), options(), true, 4000, 65_536).unwrap();
                            assert_eq!(actual, expected, "deterministic HAMT reference bytes");
                            continue;
                        }
                        for remaining in (1..=96).chain(1308..=1320).chain([2049, 4000]) {
                            for max_steps in [0, 1, 2, 3, 4, 5, 16, 63, 64, 65, 65_536, usize::MAX] {
                                let expected = synchronous_two_pass(reader, source.try_clone().unwrap(), options(), options(), deterministic, remaining, max_steps);
                                let actual = synchronous_bounded(reader, source.try_clone().unwrap(), options(), options(), deterministic, remaining, max_steps);
                                assert_eq!(actual, expected, "case={case}, deterministic={deterministic}, minor={minor:?}, remaining={remaining}, max_steps={max_steps}");
                            }
                        }
                        if !deterministic {
                            let expected = synchronous_two_pass(reader, source.try_clone().unwrap(), options(), options(), false, 4000, 65_536).unwrap();
                            let SinglePass::Complete(bytes, reductions) = synchronous_single_pass(reader, source.try_clone().unwrap(), options(), false, 4000, 65_536).expect("single emission succeeds") else { panic!("case {case} unexpectedly needs size traversal"); };
                            assert_eq!((bytes, reductions), expected, "single emission case {case}");
                        }
                    }
                }
            }).unwrap()
        }).unwrap();
    }
}
