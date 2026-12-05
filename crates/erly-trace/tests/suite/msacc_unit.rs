//! Unit tests for `erly_trace::msacc`.

use erly_etf::{BigInt, EtfFloat, Sign, Term, encode_with_prefix};
use erly_symbols::Atom;
use erly_trace::msacc::{
    MsaccCounter, MsaccData, MsaccError, MsaccKind, MsaccState, MsaccThreadType,
};

fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::Map(pairs)
}

fn data_thread_term(thread_type: &str, id: i32, counters: Vec<(&str, i32)>) -> Term {
    let counter_pairs: Vec<(Term, Term)> = counters
        .into_iter()
        .map(|(k, v)| (Term::Atom(Atom::known(k)), Term::Integer(v)))
        .collect();
    map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known(thread_type)),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(id)),
        (Term::Atom(Atom::known("counters")), map(counter_pairs)),
    ])
}

/// Build a data thread map with no `id` key, matching the shape produced by
/// `msacc:stats(type, Data)` aggregation (msacc.erl:443,469 strip `id` via
/// maps:remove/2).
fn data_thread_term_no_id(thread_type: &str, counters: Vec<(&str, i32)>) -> Term {
    let counter_pairs: Vec<(Term, Term)> = counters
        .into_iter()
        .map(|(k, v)| (Term::Atom(Atom::known(k)), Term::Integer(v)))
        .collect();
    map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known(thread_type)),
        ),
        (Term::Atom(Atom::known("counters")), map(counter_pairs)),
    ])
}

/// Like `data_thread_term` but accepts a raw `Term` for the single counter
/// value, letting callers pass `Term::BigInt` or other shapes.
fn data_thread_term_raw_counter(thread_type: &str, id: i32, state: &str, counter: Term) -> Term {
    let counter_pairs = vec![(Term::Atom(Atom::known(state)), counter)];
    map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known(thread_type)),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(id)),
        (Term::Atom(Atom::known("counters")), map(counter_pairs)),
    ])
}

fn stats_thread_term(
    thread_type: &str,
    id: i32,
    system_pct: f64,
    counters: Vec<(&str, f64, f64)>,
) -> Term {
    let counter_pairs: Vec<(Term, Term)> = counters
        .into_iter()
        .map(|(k, t, s)| {
            (
                Term::Atom(Atom::known(k)),
                map(vec![
                    (
                        Term::Atom(Atom::known("thread")),
                        Term::Float(EtfFloat::try_from(t).unwrap()),
                    ),
                    (
                        Term::Atom(Atom::known("system")),
                        Term::Float(EtfFloat::try_from(s).unwrap()),
                    ),
                ]),
            )
        })
        .collect();
    map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_stats")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known(thread_type)),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(id)),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(system_pct).unwrap()),
        ),
        (Term::Atom(Atom::known("counters")), map(counter_pairs)),
    ])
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

#[test]
fn empty_list_decodes_to_empty_data() {
    let term = Term::Nil;
    let data = erly_trace::msacc::parse_term(term).unwrap();
    assert!(data.threads().is_empty());
    // Default kind for an empty list is Data; documented in parse.rs.
    assert_eq!(data.kind(), MsaccKind::Data);
}

#[test]
fn single_data_thread_decodes() {
    let term = proper_list(vec![data_thread_term(
        "scheduler",
        0,
        vec![("emulator", 12345), ("sleep", 67890)],
    )]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    assert_eq!(data.kind(), MsaccKind::Data);
    assert_eq!(data.threads().len(), 1);
    let t = &data.threads()[0];
    assert_eq!(t.thread_type, MsaccThreadType::Scheduler);
    assert_eq!(t.id, Some(0));
    assert_eq!(t.system_percent, None);
    assert_eq!(t.counters.len(), 2);
    let by_state: std::collections::HashMap<&MsaccState, &MsaccCounter> =
        t.counters.iter().map(|(s, c)| (s, c)).collect();
    assert_eq!(
        by_state.get(&MsaccState::Emulator),
        Some(&&MsaccCounter::Microseconds(12345))
    );
    assert_eq!(
        by_state.get(&MsaccState::Sleep),
        Some(&&MsaccCounter::Microseconds(67890))
    );
}

#[test]
fn single_stats_thread_decodes() {
    let term = proper_list(vec![stats_thread_term(
        "scheduler",
        1,
        25.0,
        vec![("emulator", 50.0, 12.5), ("sleep", 50.0, 12.5)],
    )]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    assert_eq!(data.kind(), MsaccKind::Stats);
    let t = &data.threads()[0];
    assert_eq!(t.system_percent, Some(25.0));
    let emulator = t
        .counters
        .iter()
        .find(|(s, _)| matches!(s, MsaccState::Emulator))
        .unwrap();
    match &emulator.1 {
        MsaccCounter::Percent { thread, system } => {
            assert_eq!(*thread, 50.0);
            assert_eq!(*system, 12.5);
        }
        other => panic!("expected Percent, got {other:?}"),
    }
}

#[test]
fn multiple_threads_preserve_order() {
    let term = proper_list(vec![
        data_thread_term("scheduler", 0, vec![("emulator", 10)]),
        data_thread_term("scheduler", 1, vec![("emulator", 20)]),
        data_thread_term("aux", 0, vec![("aux", 30)]),
    ]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    assert_eq!(data.threads().len(), 3);
    assert_eq!(data.threads()[0].id, Some(0));
    assert_eq!(data.threads()[0].thread_type, MsaccThreadType::Scheduler);
    assert_eq!(data.threads()[1].id, Some(1));
    assert_eq!(data.threads()[2].thread_type, MsaccThreadType::Aux);
}

#[test]
fn heterogeneous_kinds_rejected() {
    let term = proper_list(vec![
        data_thread_term("scheduler", 0, vec![("emulator", 10)]),
        stats_thread_term("scheduler", 1, 50.0, vec![("emulator", 100.0, 10.0)]),
    ]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { detail } => {
            assert!(
                detail.contains("heterogeneous"),
                "unexpected detail: {detail}"
            );
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

#[test]
fn unknown_state_atom_returns_error() {
    // MsaccState is a closed enum; unknown wire atoms fail loud rather
    // than being silently wrapped.  When OTP adds a state, add the variant
    // and regenerate oracles.
    let term = proper_list(vec![data_thread_term(
        "scheduler",
        0,
        vec![("future_state_atom_42", 99)],
    )]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { ref detail } => {
            assert!(detail.contains("future_state_atom_42"), "{detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

#[test]
fn other_state_atom_maps_to_other_variant() {
    let term = proper_list(vec![data_thread_term("scheduler", 0, vec![("other", 42)])]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    let t = &data.threads()[0];
    match &t.counters[0].0 {
        MsaccState::Other => {}
        other => panic!("expected MsaccState::Other, got {other:?}"),
    }
}

#[test]
fn bigint_counter_decodes_to_u64() {
    // 5_000_000_000 > u32::MAX; encoded as BigInt with little-endian digits.
    let expected: u64 = 5_000_000_000;
    let digits: Vec<u8> = {
        let mut v = expected;
        let mut d = Vec::new();
        while v > 0 {
            d.push((v & 0xff) as u8);
            v >>= 8;
        }
        d
    };
    let counter_term = Term::BigInt(BigInt {
        sign: Sign::Positive,
        digits,
    });
    let term = proper_list(vec![data_thread_term_raw_counter(
        "scheduler",
        0,
        "emulator",
        counter_term,
    )]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    let t = &data.threads()[0];
    match &t.counters[0].1 {
        MsaccCounter::Microseconds(n) => assert_eq!(*n, expected),
        other => panic!("expected Microseconds, got {other:?}"),
    }
}

#[test]
fn unknown_thread_type_rejected() {
    let term = proper_list(vec![data_thread_term(
        "future_thread_type",
        0,
        vec![("emulator", 1)],
    )]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { detail } => {
            assert!(detail.contains("future_thread_type"), "{detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

#[test]
fn missing_dollar_type_key_rejected() {
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (Term::Atom(Atom::known("counters")), Term::Map(vec![])),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    assert!(matches!(err, MsaccError::InvalidShape { .. }));
}

#[test]
fn stats_missing_system_key_rejected() {
    // msacc_stats thread without the top-level `system` key.
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_stats")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (Term::Atom(Atom::known("counters")), Term::Map(vec![])),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { detail } => {
            assert!(detail.contains("system"), "{detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

#[test]
fn negative_id_rejected() {
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(-1)),
        (Term::Atom(Atom::known("counters")), Term::Map(vec![])),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    assert!(matches!(
        err,
        MsaccError::InvalidInteger {
            field: "thread.id",
            ..
        }
    ));
}

#[test]
fn parse_bytes_round_trip_via_etf() {
    // Encode a single-thread Data list, parse_bytes, verify shape.
    let term = proper_list(vec![data_thread_term(
        "scheduler",
        0,
        vec![("emulator", 100), ("sleep", 200)],
    )]);
    let bytes = encode_with_prefix(&term);
    let data = erly_trace::msacc::parse_bytes(&bytes).unwrap();
    assert_eq!(data.threads().len(), 1);
}

#[test]
fn parse_bytes_etf_error_surfaces_typed() {
    let bytes = vec![0xff, 0xff, 0xff]; // bogus; no version byte
    let err = erly_trace::msacc::parse_bytes(&bytes).unwrap_err();
    assert!(matches!(err, MsaccError::Etf(_)));
}

#[test]
fn improper_top_list_rejected() {
    let term = Term::List {
        elements: vec![data_thread_term("scheduler", 0, vec![])],
        tail: Box::new(Term::Atom(Atom::known("not_nil"))),
    };
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    assert!(matches!(err, MsaccError::InvalidShape { .. }));
}

// --- ERTS_MSACC_STATE_COUNTERS counter shapes ---

// ERTS_MSACC_STATE_COUNTERS builds emit a {PerfCount, StateCount} 2-tuple
// for each counter in a Data map (erl_msacc.c:188-195); msacc.erl:308-312
// converts PerfCount to microseconds before re-wrapping. decode_data_counter
// accepts the 2-tuple and produces MsaccCounter::MicrosecondsWithCount.
#[test]
fn data_counter_perf_counter_tuple_decodes() {
    // {12345, 67} -- microseconds and state-transition count.
    let tuple_term = Term::Tuple(vec![Term::Integer(12345), Term::Integer(67)]);
    let counter_pairs = vec![(Term::Atom(Atom::known("emulator")), tuple_term)];
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (
            Term::Atom(Atom::known("counters")),
            Term::Map(counter_pairs),
        ),
    ])]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    let t = &data.threads()[0];
    match &t.counters[0].1 {
        MsaccCounter::MicrosecondsWithCount { us, count } => {
            assert_eq!(*us, 12345, "microseconds mismatch");
            assert_eq!(*count, 67, "state-transition count mismatch");
        }
        other => panic!("expected MicrosecondsWithCount, got {other:?}"),
    }
}

// ERTS_MSACC_STATE_COUNTERS adds a `cnt` key to each stats counter map
// (msacc.erl:427-434); decode_stats_counter accepts `cnt` and produces
// MsaccCounter::PercentWithCount carrying the state-transition count.
#[test]
fn stats_counter_cnt_key_decodes() {
    let counter_map = map(vec![
        (
            Term::Atom(Atom::known("thread")),
            Term::Float(EtfFloat::try_from(50.0).unwrap()),
        ),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(25.0).unwrap()),
        ),
        (Term::Atom(Atom::known("cnt")), Term::Integer(42)),
    ]);
    let counter_pairs = vec![(Term::Atom(Atom::known("emulator")), counter_map)];
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_stats")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(25.0).unwrap()),
        ),
        (
            Term::Atom(Atom::known("counters")),
            Term::Map(counter_pairs),
        ),
    ])]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    let t = &data.threads()[0];
    match &t.counters[0].1 {
        MsaccCounter::PercentWithCount {
            thread,
            system,
            count,
        } => {
            assert_eq!(*thread, 50.0, "thread percent mismatch");
            assert_eq!(*system, 25.0, "system percent mismatch");
            assert_eq!(*count, 42, "cnt mismatch");
        }
        other => panic!("expected PercentWithCount, got {other:?}"),
    }
}

// A genuinely unknown key in a stats counter map must still surface as a
// typed error rather than being silently dropped.
#[test]
fn stats_counter_unknown_key_returns_error() {
    let counter_map = map(vec![
        (
            Term::Atom(Atom::known("thread")),
            Term::Float(EtfFloat::try_from(50.0).unwrap()),
        ),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(25.0).unwrap()),
        ),
        (Term::Atom(Atom::known("future_key_xyz")), Term::Integer(99)),
    ]);
    let counter_pairs = vec![(Term::Atom(Atom::known("emulator")), counter_map)];
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_stats")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(25.0).unwrap()),
        ),
        (
            Term::Atom(Atom::known("counters")),
            Term::Map(counter_pairs),
        ),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { ref detail } => {
            assert!(detail.contains("future_key_xyz"), "detail: {detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

// An unknown key in a thread map must surface as a typed error rather
// than being silently dropped, matching the counters-map behaviour.
#[test]
fn thread_map_unknown_key_returns_error() {
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (Term::Atom(Atom::known("counters")), Term::Map(vec![])),
        (Term::Atom(Atom::known("future_key_abc")), Term::Integer(1)),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { ref detail } => {
            assert!(detail.contains("future_key_abc"), "detail: {detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

// `system` only ever appears alongside `'$type' => msacc_stats`: OTP adds
// it in `get_thread_perc/2`, which rewrites `'$type'` in the same map
// update. A `msacc_data` map carrying `system` is therefore a shape OTP
// cannot emit, and the decoder rejects it rather than silently dropping
// the field.
#[test]
fn data_thread_with_system_key_returns_error() {
    let term = proper_list(vec![map(vec![
        (
            Term::Atom(Atom::known("$type")),
            Term::Atom(Atom::known("msacc_data")),
        ),
        (
            Term::Atom(Atom::known("type")),
            Term::Atom(Atom::known("scheduler")),
        ),
        (Term::Atom(Atom::known("id")), Term::Integer(0)),
        (Term::Atom(Atom::known("counters")), Term::Map(vec![])),
        (
            Term::Atom(Atom::known("system")),
            Term::Float(EtfFloat::try_from(1.5).unwrap()),
        ),
    ])]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { ref detail } => {
            assert!(detail.contains("`system`"), "detail: {detail}");
        }
        other => panic!("expected InvalidShape, got {other:?}"),
    }
}

mod prop {
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 1024,
            ..ProptestConfig::default()
        })]

        #[test]
        fn parse_bytes_does_not_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = erly_trace::msacc::parse_bytes(&bytes);
        }
    }
}

/// `MsaccData` is constructed; demonstrate `MsaccData::default`-
/// equivalent expectations on the empty path.
#[test]
fn data_accessors_smoke_test() {
    let data: MsaccData = erly_trace::msacc::parse_term(Term::Nil).unwrap();
    assert!(data.threads().is_empty());
    assert_eq!(data.kind(), MsaccKind::Data);
}

// Closed-enum discipline: unknown wire state atoms surface as
// MsaccError::InvalidShape rather than being silently wrapped as an
// Unknown variant. The detail names the offending atom so callers can
// trace which OTP capture introduced it. Aligns with the ProcessStatus /
// ProcessPriority / memory-key parsers (ecosystem-citizenship.md).
#[test]
fn unknown_state_atom_returns_invalid_shape_error() {
    let term = proper_list(vec![data_thread_term(
        "scheduler",
        0,
        vec![("future_state_xyz", 99)],
    )]);
    let err = erly_trace::msacc::parse_term(term).unwrap_err();
    match err {
        MsaccError::InvalidShape { ref detail } => {
            assert!(
                detail.contains("future_state_xyz"),
                "detail should name the unknown atom, got: {detail}"
            );
        }
        other => panic!("expected InvalidShape for unknown state atom, got {other:?}"),
    }
}

// Type-merged thread maps drop the `id` field: msacc:stats(type, Data)
// aggregates threads by type via maps:remove(id, M0) at msacc.erl:443,469,
// and the documented call path at msacc.erl:244-246 produces a type-merged
// reply without `id`. The parser accepts a thread map where `id` is absent
// and produces MsaccThread { id: None, ... }.
#[test]
fn type_merged_thread_without_id_decodes() {
    let term = proper_list(vec![data_thread_term_no_id(
        "scheduler",
        vec![("emulator", 1000), ("sleep", 2000)],
    )]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    assert_eq!(data.kind(), MsaccKind::Data);
    assert_eq!(data.threads().len(), 1);
    let t = &data.threads()[0];
    assert_eq!(t.id, None, "type-merged thread should have id == None");
    assert_eq!(t.thread_type, MsaccThreadType::Scheduler);
    assert_eq!(t.counters.len(), 2);
}

// The C wire atom for fullsweep GC is "gc_full" (erl_msacc.h:119), not the
// "gc_fullsweep" that appears in the Erlang type spec at msacc.erl:138
// (a doc artifact). A capture with extended states enabled carries
// "gc_full"; it decodes to MsaccState::GcFullsweep.
#[test]
fn gc_full_wire_atom_decodes_to_gc_fullsweep() {
    let term = proper_list(vec![data_thread_term(
        "scheduler",
        0,
        vec![("gc_full", 4321)],
    )]);
    let data = erly_trace::msacc::parse_term(term).unwrap();
    let t = &data.threads()[0];
    match &t.counters[0].0 {
        MsaccState::GcFullsweep => {}
        other => panic!("expected GcFullsweep for wire atom 'gc_full', got {other:?}"),
    }
}

// Exhaustive mapping: all 15 wire atoms -> expected MsaccState variants.
//
// Atom spellings are pinned to erts/emulator/beam/erl_msacc.h:111-125
// (the definitive C-level source); the Erlang-side alias list at
// lib/runtime_tools/src/msacc.erl:138 is included for cross-reference.
//
// The 7 non-extended states (aux, check_io, emulator, gc, other, port,
// sleep) are covered by the differential oracle (a standard OTP build,
// ERTS_ENABLE_MSACC=1).  The 8 extended states (alloc, bif, busy_wait,
// ets, gc_full, nif, send, timers) require a custom ERTS_ENABLE_MSACC=2
// build and are therefore validated here via constructed Terms only.
// See the "Oracle posture" and "Deferred" sections in
// `erly-trace` crate docs for the full rationale.
#[test]
fn all_15_state_wire_atoms_decode_to_expected_variants() {
    let cases: &[(&str, MsaccState)] = &[
        ("alloc", MsaccState::Alloc),
        ("aux", MsaccState::Aux),
        ("bif", MsaccState::Bif),
        ("busy_wait", MsaccState::BusyWait),
        ("check_io", MsaccState::CheckIo),
        ("emulator", MsaccState::Emulator),
        ("ets", MsaccState::Ets),
        ("gc", MsaccState::Gc),
        // "gc_full" on the wire (erl_msacc.h:119); variant named GcFullsweep.
        ("gc_full", MsaccState::GcFullsweep),
        ("nif", MsaccState::Nif),
        ("other", MsaccState::Other),
        ("port", MsaccState::Port),
        ("send", MsaccState::Send),
        ("sleep", MsaccState::Sleep),
        ("timers", MsaccState::Timers),
    ];
    for (wire_atom, expected) in cases {
        let term = proper_list(vec![data_thread_term("scheduler", 0, vec![(wire_atom, 1)])]);
        let data = erly_trace::msacc::parse_term(term)
            .unwrap_or_else(|e| panic!("parse_term failed for wire atom '{wire_atom}': {e}"));
        let state = &data.threads()[0].counters[0].0;
        assert_eq!(
            state, expected,
            "wire atom '{wire_atom}' should decode to {expected:?}"
        );
    }
}

// Shape errors summarize the unexpected term with erly-etf's
// `describe_term` instead of Debug-dumping it, so a large nested
// term cannot inflate the diagnostic string.
#[test]
fn shape_error_summarizes_term_without_dumping_contents() {
    // A top-level map (never a valid msacc term) whose nested values
    // carry distinctive content that must not appear in the detail.
    let nested = map(vec![
        (
            Term::Atom(Atom::known("counters")),
            Term::List {
                elements: vec![Term::Binary(vec![0x41; 1024])],
                tail: Box::new(Term::Nil),
            },
        ),
        (Term::Atom(Atom::known("type")), Term::SmallInteger(7)),
    ]);
    let err = erly_trace::msacc::parse_term(nested).unwrap_err();
    let MsaccError::InvalidShape { detail } = &err else {
        panic!("expected InvalidShape, got {err:?}");
    };
    // The outer shape is summarized (a map with two entries).
    assert!(
        detail.contains("map(2)"),
        "expected shape summary, got: {detail}"
    );
    assert!(
        !detail.contains("counters"),
        "nested contents leaked into the diagnostic: {detail}"
    );
}
