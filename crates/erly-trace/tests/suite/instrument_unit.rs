//! Unit tests for `erly_trace::instrument`.

use erly_etf::{BigInt, Sign, Term, encode_with_prefix};
use erly_symbols::{Atom, Pid, Port};
use erly_trace::instrument::{AllocationOrigin, InstrumentError};

fn ok_envelope(inner: Term) -> Term {
    Term::Tuple(vec![Term::Atom(Atom::known("ok")), inner])
}

fn proper_list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}

/// An `INTEGER_EXT` term (signed 32-bit), as opposed to `SmallInteger`.
fn integer(n: i32) -> Term {
    Term::Integer(n)
}

fn u64_to_bigint_digits(mut v: u64) -> Vec<u8> {
    let mut digits = Vec::new();
    while v > 0 {
        digits.push((v & 0xff) as u8);
        v >>= 8;
    }
    if digits.is_empty() {
        digits.push(0);
    }
    digits
}

fn histogram_tuple(values: Vec<u64>) -> Term {
    Term::Tuple(
        values
            .into_iter()
            .map(|v| {
                if v <= u8::MAX as u64 {
                    Term::SmallInteger(v as u8)
                } else if let Ok(i) = i32::try_from(v) {
                    Term::Integer(i)
                } else {
                    Term::BigInt(BigInt {
                        sign: Sign::Positive,
                        digits: u64_to_bigint_digits(v),
                    })
                }
            })
            .collect(),
    )
}

// ===========================================================================
// allocations -- happy paths
// ===========================================================================

#[test]
fn allocations_named_origin_decodes() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![
                (
                    Term::Atom(Atom::known("heap")),
                    histogram_tuple(vec![1, 2, 3]),
                ),
                (
                    Term::Atom(Atom::known("binary")),
                    histogram_tuple(vec![0, 5]),
                ),
            ]),
        )]),
    ]));

    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    assert_eq!(allocs.histogram_start(), 128);
    assert_eq!(allocs.unscanned_size(), 0);
    assert_eq!(allocs.origins().len(), 1);

    let origin = &allocs.origins()[0];
    match &origin.origin {
        AllocationOrigin::Named(a) => assert_eq!(a.as_str(), "system"),
        other => panic!("expected Named, got {other:?}"),
    }
    assert_eq!(origin.types.len(), 2);
    assert_eq!(origin.types[0].block_type.as_str(), "heap");
    assert_eq!(origin.types[0].buckets, vec![1, 2, 3]);
    assert_eq!(origin.types[1].block_type.as_str(), "binary");
    assert_eq!(origin.types[1].buckets, vec![0, 5]);
}

#[test]
fn allocations_mfa_origin_decodes() {
    let mfa = Term::Tuple(vec![
        Term::Atom(Atom::known("my_module")),
        Term::Atom(Atom::known("my_fun")),
        integer(2),
    ]);
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(mfa, Term::Map(vec![]))]),
    ]));

    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    let origin = &allocs.origins()[0].origin;
    match origin {
        AllocationOrigin::Mfa {
            module,
            function,
            arity,
        } => {
            assert_eq!(module.as_str(), "my_module");
            assert_eq!(function.as_str(), "my_fun");
            assert_eq!(*arity, 2);
        }
        other => panic!("expected Mfa, got {other:?}"),
    }
}

#[test]
fn allocations_pid_origin_decodes() {
    // `flags => [per_process]` produces unregistered pids as map
    // keys (registered pids are substituted upstream). Hand-built
    // since the default fixtures stay simple.
    let pid = Pid::new(Atom::known("erly@host"), 42, 0, 0);
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(Term::Pid(pid.clone()), Term::Map(vec![]))]),
    ]));
    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    let origin = &allocs.origins()[0].origin;
    match origin {
        AllocationOrigin::Pid(p) => assert_eq!(p, &pid),
        other => panic!("expected Pid, got {other:?}"),
    }
}

#[test]
fn allocations_port_origin_decodes() {
    let port = Port::new(Atom::known("erly@host"), 7, 0);
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(Term::Port(port.clone()), Term::Map(vec![]))]),
    ]));
    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    let origin = &allocs.origins()[0].origin;
    match origin {
        AllocationOrigin::Port(p) => assert_eq!(p, &port),
        other => panic!("expected Port, got {other:?}"),
    }
}

#[test]
fn allocations_unscanned_size_round_trips() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(4096),
        Term::Map(vec![]),
    ]));
    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    assert_eq!(allocs.unscanned_size(), 4096);
}

#[test]
fn allocations_round_trip_through_etf_bytes() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(512),
        integer(4096),
        Term::Map(vec![(
            Term::Atom(Atom::known("prim_file")),
            Term::Map(vec![(
                Term::Atom(Atom::known("driver_event_state")),
                histogram_tuple(vec![10, 20, 0, 0]),
            )]),
        )]),
    ]));
    let bytes = encode_with_prefix(&term);
    let allocs = erly_trace::instrument::parse_allocations_bytes(&bytes).unwrap();
    // The byte path decodes to exactly what the term path yields.
    assert_eq!(
        allocs,
        erly_trace::instrument::parse_allocations_term(term).unwrap()
    );
    assert_eq!(allocs.histogram_start(), 512);
    assert_eq!(allocs.unscanned_size(), 4096);
    let origin = &allocs.origins()[0];
    match &origin.origin {
        AllocationOrigin::Named(a) => assert_eq!(a.as_str(), "prim_file"),
        other => panic!("expected Named, got {other:?}"),
    }
    assert_eq!(origin.types[0].block_type.as_str(), "driver_event_state");
    assert_eq!(origin.types[0].buckets, vec![10, 20, 0, 0]);
}

// ===========================================================================
// allocations -- error variants
// ===========================================================================

#[test]
fn allocations_not_enabled_envelope() {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("not_enabled")),
    ]);
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::NotEnabled));
}

#[test]
fn allocations_bad_envelope_tag() {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("oops")),
        Term::Atom(Atom::known("whatever")),
    ]);
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_unknown_error_reason() {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("something_else")),
    ]);
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_envelope_not_tuple() {
    let err = erly_trace::instrument::parse_allocations_term(Term::Nil).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_inner_not_3_tuple() {
    let term = ok_envelope(Term::Tuple(vec![integer(128), integer(0)]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_origins_not_map() {
    let term = ok_envelope(Term::Tuple(vec![integer(128), integer(0), Term::Nil]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_invalid_origin_shape() {
    let bad = Term::Tuple(vec![integer(1), integer(2)]);
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(bad, Term::Map(vec![]))]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidOrigin { .. }));
}

#[test]
fn allocations_negative_histogram_start_rejected() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(-1),
        integer(0),
        Term::Map(vec![]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(
        err,
        InstrumentError::InvalidInteger {
            field: "histogram_start",
            ..
        }
    ));
}

#[test]
fn allocations_histogram_bucket_negative_rejected() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![(
                Term::Atom(Atom::known("heap")),
                Term::Tuple(vec![integer(1), integer(-3)]),
            )]),
        )]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(
        err,
        InstrumentError::InvalidInteger {
            field: "block_histogram",
            ..
        }
    ));
}

#[test]
fn allocations_histogram_not_tuple_rejected() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![(Term::Atom(Atom::known("heap")), Term::Nil)]),
        )]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn allocations_block_type_key_not_atom() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![(integer(42), histogram_tuple(vec![0]))]),
        )]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

// ===========================================================================
// carriers -- happy paths
// ===========================================================================

#[test]
fn carriers_decode_one_entry() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("binary_alloc")),
        Term::Atom(Atom::known("false")),
        integer(32768),
        integer(0),
        proper_list(vec![Term::Tuple(vec![
            Term::Atom(Atom::known("binary_alloc")),
            integer(15),
            integer(4304),
        ])]),
        histogram_tuple(vec![3, 0, 0, 0, 1, 0, 0, 0]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));

    // These checks pin that each supplied field is retained as given;
    // the block size each free-block bucket stands for follows from
    // `histogram_start` and is not checked here.
    let carriers = erly_trace::instrument::parse_carriers_term(term).unwrap();
    assert_eq!(carriers.histogram_start(), 512);
    assert_eq!(carriers.carriers().len(), 1);

    let c = &carriers.carriers()[0];
    assert_eq!(c.allocator_type.as_str(), "binary_alloc");
    assert!(!c.in_pool);
    assert_eq!(c.total_size, 32768);
    assert_eq!(c.unscanned_size, 0);
    assert_eq!(c.allocations.len(), 1);
    assert_eq!(c.allocations[0].block_type.as_str(), "binary_alloc");
    assert_eq!(c.allocations[0].count, 15);
    assert_eq!(c.allocations[0].total_bytes, 4304);
    assert_eq!(c.free_blocks, vec![3, 0, 0, 0, 1, 0, 0, 0]);
}

#[test]
fn carriers_empty_allocations_list_accepted() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("eheap_alloc")),
        Term::Atom(Atom::known("true")),
        integer(8192),
        integer(0),
        Term::Nil,
        histogram_tuple(vec![0, 0, 0, 0]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let carriers = erly_trace::instrument::parse_carriers_term(term).unwrap();
    let c = &carriers.carriers()[0];
    assert!(c.in_pool);
    assert!(c.allocations.is_empty());
}

#[test]
fn carriers_round_trip_through_etf_bytes() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("driver_alloc")),
        Term::Atom(Atom::known("false")),
        integer(262144),
        integer(0),
        proper_list(vec![Term::Tuple(vec![
            Term::Atom(Atom::known("driver_alloc")),
            integer(1),
            integer(32784),
        ])]),
        histogram_tuple(vec![0; 8]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let bytes = encode_with_prefix(&term);
    let carriers = erly_trace::instrument::parse_carriers_bytes(&bytes).unwrap();
    // The byte path decodes to exactly what the term path yields.
    assert_eq!(
        carriers,
        erly_trace::instrument::parse_carriers_term(term).unwrap()
    );
    let c = &carriers.carriers()[0];
    assert_eq!(c.allocator_type.as_str(), "driver_alloc");
    assert!(!c.in_pool);
    assert_eq!(c.total_size, 262144);
    assert_eq!(c.unscanned_size, 0);
    assert_eq!(c.allocations.len(), 1);
    assert_eq!(c.allocations[0].block_type.as_str(), "driver_alloc");
    assert_eq!(c.allocations[0].count, 1);
    assert_eq!(c.allocations[0].total_bytes, 32784);
    assert_eq!(c.free_blocks, vec![0; 8]);
}

// ===========================================================================
// carriers -- error variants
// ===========================================================================

#[test]
fn carriers_not_enabled_envelope() {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("error")),
        Term::Atom(Atom::known("not_enabled")),
    ]);
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::NotEnabled));
}

#[test]
fn carriers_inner_not_2_tuple() {
    let term = ok_envelope(Term::Tuple(vec![integer(512)]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn carriers_carrier_not_6_tuple() {
    let bad = Term::Tuple(vec![Term::Atom(Atom::known("foo")); 5]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![bad])]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn carriers_in_pool_not_boolean() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("eheap_alloc")),
        Term::Atom(Atom::known("maybe")),
        integer(0),
        integer(0),
        Term::Nil,
        histogram_tuple(vec![]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(
        matches!(&err, InstrumentError::InvalidShape { detail }
            if detail.starts_with("carrier.in_pool is not a boolean atom")),
        "expected an in_pool shape error, got {err:?}"
    );
}

#[test]
fn carriers_in_pool_not_atom() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("eheap_alloc")),
        integer(1),
        integer(0),
        integer(0),
        Term::Nil,
        histogram_tuple(vec![]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(
        matches!(&err, InstrumentError::InvalidShape { detail }
            if detail.starts_with("carrier.in_pool is not a boolean atom")),
        "expected an in_pool shape error, got {err:?}"
    );
}

#[test]
fn carriers_allocation_3tuple_size_negative_rejected() {
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("eheap_alloc")),
        Term::Atom(Atom::known("false")),
        integer(0),
        integer(0),
        proper_list(vec![Term::Tuple(vec![
            Term::Atom(Atom::known("heap")),
            integer(1),
            integer(-1),
        ])]),
        histogram_tuple(vec![]),
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(matches!(
        err,
        InstrumentError::InvalidInteger {
            field: "carrier.allocation.size",
            ..
        }
    ));
}

#[test]
fn carriers_top_list_not_list() {
    let term = ok_envelope(Term::Tuple(vec![
        integer(512),
        Term::Atom(Atom::known("nope")),
    ]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

#[test]
fn carriers_envelope_not_tuple() {
    let err = erly_trace::instrument::parse_carriers_term(Term::Nil).unwrap_err();
    assert!(matches!(err, InstrumentError::InvalidShape { .. }));
}

// ===========================================================================
// histogram_start bounds: OTP's `instrument` wrappers accept only
// 1 <= HistStart <= (1 bsl 28) (the `dispatch_gather/4` guard), so the
// decoder rejects values outside that range on both result kinds.
// ===========================================================================

#[test]
fn allocations_histogram_start_zero_rejected() {
    // The wrapper guard requires HistStart >= 1; 0 is invalid.
    let term = ok_envelope(Term::Tuple(vec![
        integer(0), // histogram_start = 0, out of range
        integer(0),
        Term::Map(vec![]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentError::InvalidInteger {
                field: "histogram_start",
                ..
            }
        ),
        "expected InvalidInteger for histogram_start, got {err:?}"
    );
}

#[test]
fn allocations_histogram_start_above_max_rejected() {
    // The wrapper guard requires HistStart <= (1 bsl 28); (1 bsl 28) + 1 is
    // out of range.
    let term = ok_envelope(Term::Tuple(vec![
        Term::Integer((1i32 << 28) + 1), // histogram_start = 2^28 + 1
        integer(0),
        Term::Map(vec![]),
    ]));
    let err = erly_trace::instrument::parse_allocations_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentError::InvalidInteger {
                field: "histogram_start",
                ..
            }
        ),
        "expected InvalidInteger for histogram_start, got {err:?}"
    );
}

#[test]
fn carriers_histogram_start_out_of_range_rejected() {
    for start in [0, (1i32 << 28) + 1] {
        let term = ok_envelope(Term::Tuple(vec![integer(start), Term::Nil]));
        let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
        assert!(
            matches!(
                err,
                InstrumentError::InvalidInteger {
                    field: "histogram_start",
                    ..
                }
            ),
            "start {start}: expected InvalidInteger for histogram_start, got {err:?}"
        );
    }
}

// ===========================================================================
// histogram_width upper bound: arity > 32 rejected; 0 accepted
// ===========================================================================

#[test]
fn histogram_tuple_arity_33_rejected() {
    // OTP cannot emit a histogram with more than 32 slots (the `instrument`
    // wrapper guard requires HistWidth <= 32). A 33-element tuple is
    // structurally invalid output.
    let carrier = Term::Tuple(vec![
        Term::Atom(Atom::known("erts_alloc")),
        Term::Atom(Atom::known("false")),
        integer(4096),
        integer(0),
        Term::Nil,
        histogram_tuple(vec![0u64; 33]), // 33 buckets -- over the limit
    ]);
    let term = ok_envelope(Term::Tuple(vec![integer(512), proper_list(vec![carrier])]));
    let err = erly_trace::instrument::parse_carriers_term(term).unwrap_err();
    assert!(
        matches!(
            err,
            InstrumentError::InvalidInteger {
                field: "carrier.free_blocks",
                ..
            }
        ),
        "expected InvalidInteger for carrier.free_blocks arity, got {err:?}"
    );
}

// ===========================================================================
// histogram BigInt bucket values: values > i32::MAX round-trip
// ===========================================================================

#[test]
fn histogram_with_value_exceeding_i32_max_decodes() {
    // A bucket count just above i32::MAX exercises the BigInt encoding path
    // through histogram_tuple and the term_to_u64 BigInt branch in the decoder.
    let large: u64 = i32::MAX as u64 + 1;
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![(
                Term::Atom(Atom::known("heap")),
                histogram_tuple(vec![large]),
            )]),
        )]),
    ]));
    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    assert_eq!(allocs.origins()[0].types[0].buckets, vec![large]);
}

#[test]
fn histogram_with_bigint_bucket_decodes() {
    // A u64::MAX bucket exercises the multi-byte BigInt path.
    let very_large: u64 = u64::MAX;
    let term = ok_envelope(Term::Tuple(vec![
        integer(128),
        integer(0),
        Term::Map(vec![(
            Term::Atom(Atom::known("system")),
            Term::Map(vec![(
                Term::Atom(Atom::known("heap")),
                histogram_tuple(vec![very_large]),
            )]),
        )]),
    ]));
    let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
    assert_eq!(allocs.origins()[0].types[0].buckets, vec![very_large]);
}

// ===========================================================================
// histogram-arity preservation: decoded length matches the term's tuple arity
// ===========================================================================

#[test]
fn histogram_decoded_len_equals_tuple_arity() {
    // Construct histogram terms of varying widths directly (no ETF bytes) and
    // assert the decoded bucket vector keeps each tuple's arity. Uses the
    // allocations path through a single named origin.
    for n in 0u64..=32 {
        let values: Vec<u64> = (0..n).collect();
        let term = ok_envelope(Term::Tuple(vec![
            integer(128),
            integer(0),
            Term::Map(vec![(
                Term::Atom(Atom::known("system")),
                Term::Map(vec![(
                    Term::Atom(Atom::known("heap")),
                    histogram_tuple(values),
                )]),
            )]),
        ]));
        let allocs = erly_trace::instrument::parse_allocations_term(term).unwrap();
        assert_eq!(
            allocs.origins()[0].types[0].buckets.len(),
            n as usize,
            "width {} should round-trip with decoded len {}",
            n,
            n
        );
    }
}

// ===========================================================================
// property: arbitrary bytes never panic
//
// Sampled evidence only: 256 random inputs of at most 512 bytes each, with
// results discarded. Random bytes rarely form a valid envelope, so these
// properties check panic freedom on malformed input; the direct-term tests
// above cover accepted structures.
// ===========================================================================

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn allocations_arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = erly_trace::instrument::parse_allocations_bytes(&bytes);
    }

    #[test]
    fn carriers_arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
        let _ = erly_trace::instrument::parse_carriers_bytes(&bytes);
    }
}
