//! Resource and progress laws over the real resident reader and writer.

use super::*;
#[path = "../../../tests/support/selected_bif.rs"]
mod selected_bif;

fn retained_coordinates(frames: &[Frame]) -> usize {
    frames
        .iter()
        .map(|frame| match frame {
            Frame::Value(_)
            | Frame::Tuple { .. }
            | Frame::Fun { .. }
            | Frame::BigInt { .. }
            | Frame::Binary { .. }
            | Frame::Record { .. }
            | Frame::ListEmit { .. } => 1,
            Frame::ListScan { .. } => 2,
            Frame::MapStream { pending, .. } => 1 + 2 * usize::from(pending.is_some()),
            Frame::MapCollect { pairs, pending, .. } => {
                1 + 2 * pairs.len() + 2 * usize::from(pending.is_some())
            }
            Frame::Map { pairs, .. } => 2 * pairs.len(),
            // Collection already exposes the complete pair bank before sorting.
            Frame::MapSort { .. } | Frame::End => 0,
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
    let resident = selected_bif::Resident::new(&[value]);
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
fn streamed_map_rejects_missing_and_extra_provider_pairs() {
    let resident = selected_bif::Resident::new(&[map(2)]);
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
                    let mut frames = vec![Frame::MapStream {
                        source: source.try_clone().unwrap(),
                        cursor: RegionSetEtfEncodeMapCursor::default(),
                        remaining,
                        pending: None,
                    }];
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
