//! Unit tests for the `erly_trace::cover` module.
//!
//! Real-fixture differential tests live in `tests/suite/cover_oracle.rs`.
//! These tests exercise the parser with hand-built byte sequences: error
//! variants, the `'$size'` indirection (which OTP's `cover.erl write/2`
//! emits whenever a compressed `term_to_binary` blob exceeds its 1-byte
//! length prefix), truncation modes, and proptest panic-freeness.
//!
//! All test fixtures are constructed via erly-etf's encoder so they
//! stay in lockstep with whatever ETF-version compatibility the
//! workspace pins.

use erly_etf::{Term, encode_with_prefix};
use erly_symbols::Atom;
use erly_trace::cover::{Bump, CoverData, CoverError, CoverItem};

// ----- helpers --------------------------------------------------------

/// Frame an ETF-encoded blob behind a 1-byte size prefix.
///
/// Panics if `blob.len() > 255`; for over-255-byte blobs use
/// [`frame_with_size_indirection`].
fn frame_byte_prefix(blob: &[u8]) -> Vec<u8> {
    assert!(blob.len() <= 255, "use frame_with_size_indirection");
    let mut out = Vec::with_capacity(1 + blob.len());
    out.push(blob.len() as u8);
    out.extend_from_slice(blob);
    out
}

/// Build a `{'$size', N}` indirection wrapper followed by the actual
/// blob. `N` is the byte size of `inner_blob`.
fn frame_with_size_indirection(inner_blob: &[u8]) -> Vec<u8> {
    let size_term = Term::Tuple(vec![
        Term::Atom(Atom::known("$size")),
        // Use Integer (i32) so we don't need to worry about
        // SmallInteger range; cover writes whatever term_to_binary
        // chooses for the size, which is integer-typed.
        Term::Integer(i32::try_from(inner_blob.len()).expect("size fits in i32")),
    ]);
    let outer_blob = encode_with_prefix(&size_term);
    assert!(
        outer_blob.len() <= 255,
        "outer indirection wrapper must fit in 1-byte prefix"
    );
    let mut out = Vec::with_capacity(1 + outer_blob.len() + inner_blob.len());
    out.push(outer_blob.len() as u8);
    out.extend_from_slice(&outer_blob);
    out.extend_from_slice(inner_blob);
    out
}

/// Build a `{file, Module, FilePath}` term encoded as ETF bytes (with
/// the leading 131 version byte).
fn file_decl_blob(module: &str, path: &str) -> Vec<u8> {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("file")),
        Term::Atom(Atom::known(module)),
        // Encode path as a list of small integers (Erlang-style
        // string), which is what term_to_binary emits for the BEAM-
        // path strings cover sees in real exports.
        path_as_list_term(path),
    ]);
    encode_with_prefix(&term)
}

/// Build a `{{bump, M, F, A, C, L}, Count}` term encoded as ETF bytes.
fn bump_blob(m: &str, f: &str, a: u32, c: u32, l: u32, count: u64) -> Vec<u8> {
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known(m)),
        Term::Atom(Atom::known(f)),
        Term::Integer(i32::try_from(a).unwrap()),
        Term::Integer(i32::try_from(c).unwrap()),
        Term::Integer(i32::try_from(l).unwrap()),
    ]);
    let outer = Term::Tuple(vec![
        inner,
        // Counts use i32 here so the helper stays simple; counts beyond
        // i32 are covered below: a BigInt count past u32::MAX decoding
        // successfully (`count_above_u32_max_decodes`) and out-of-range
        // counts surfacing typed errors (the overflow tests).
        Term::Integer(i32::try_from(count).expect("test count fits in i32")),
    ]);
    encode_with_prefix(&outer)
}

/// Encode a Rust `&str` as a list of small integers (codepoints).
/// Matches the shape `term_to_binary/1` produces for ASCII strings.
fn path_as_list_term(path: &str) -> Term {
    if path.is_empty() {
        return Term::Nil;
    }
    let elements: Vec<Term> = path
        .chars()
        .map(|c| {
            let cp = u32::from(c);
            if cp <= u32::from(u8::MAX) {
                Term::SmallInteger(cp as u8)
            } else {
                Term::Integer(i32::try_from(cp).expect("codepoint fits in i32"))
            }
        })
        .collect();
    Term::List {
        elements,
        tail: Box::new(Term::Nil),
    }
}

// ----- happy-path framing --------------------------------------------

#[test]
fn empty_input_yields_empty_data() {
    let data = erly_trace::cover::parse(&[]).unwrap();
    assert!(data.is_empty());
    assert_eq!(data.len(), 0);
    assert_eq!(data.path(), None);
    assert_eq!(data.modules().count(), 0);
    assert_eq!(data.bumps().count(), 0);
}

#[test]
fn empty_input_iter_terminates_cleanly() {
    let mut iter = erly_trace::cover::parse_iter(&[]);
    assert!(iter.next().is_none());
    // Should still be `None` on subsequent calls.
    assert!(iter.next().is_none());
}

#[test]
fn single_file_decl_decodes() {
    let blob = file_decl_blob("worker", "/build/src/worker.erl");
    let bytes = frame_byte_prefix(&blob);
    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.len(), 1);
    let modules: Vec<_> = data.modules().collect();
    assert_eq!(modules.len(), 1);
    assert_eq!(modules[0].0.as_str(), "worker");
    assert_eq!(modules[0].1, "/build/src/worker.erl");
}

#[test]
fn single_bump_decodes() {
    let blob = bump_blob("worker", "loop", 0, 1, 42, 17);
    let bytes = frame_byte_prefix(&blob);
    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.len(), 1);
    let bumps: Vec<&Bump> = data.bumps().collect();
    assert_eq!(bumps.len(), 1);
    assert_eq!(bumps[0].module.as_str(), "worker");
    assert_eq!(bumps[0].function.as_str(), "loop");
    assert_eq!(bumps[0].arity, 0);
    assert_eq!(bumps[0].clause, 1);
    assert_eq!(bumps[0].line, 42);
    assert_eq!(bumps[0].count, 17);
}

#[test]
fn file_decl_then_bumps_in_order() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&frame_byte_prefix(&file_decl_blob("m", "/m.erl")));
    bytes.extend_from_slice(&frame_byte_prefix(&bump_blob("m", "f", 1, 1, 10, 5)));
    bytes.extend_from_slice(&frame_byte_prefix(&bump_blob("m", "f", 1, 1, 11, 9)));

    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.len(), 3);
    assert!(matches!(data.items()[0], CoverItem::FileDecl { .. }));
    assert!(matches!(data.items()[1], CoverItem::Bump(_)));
    assert!(matches!(data.items()[2], CoverItem::Bump(_)));
    assert_eq!(
        data.bumps().map(|b| b.line).collect::<Vec<_>>(),
        vec![10, 11]
    );
}

// ----- $size indirection ---------------------------------------------

#[test]
fn size_indirection_decodes_when_inner_blob_fits_in_first_prefix() {
    // Indirection works for any inner-blob size; we exercise the path
    // with a small inner blob to keep the test focused on the
    // indirection mechanic rather than on a full >255-byte payload.
    // (OTP's cover.erl write/2 emits this wrapper for any element
    // whose compressed encoding exceeds 255 bytes.)
    let inner = bump_blob("m", "f", 0, 1, 100, 1);
    let bytes = frame_with_size_indirection(&inner);

    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.len(), 1);
    let bumps: Vec<_> = data.bumps().collect();
    assert_eq!(bumps[0].line, 100);
}

#[test]
fn size_indirection_with_actual_oversize_blob() {
    // Build a FileDecl whose ETF blob exceeds 255 bytes so the framing
    // must use the {'$size', N} indirection: a 2000-character path of
    // repeating letters, encoded directly (no compression involved;
    // the parser only cares about ETF decode, and OTP's writer applies
    // the same indirection to compressed and plain blobs alike).
    let long_path: String = (0..2000).map(|i| ((i % 26) as u8 + b'a') as char).collect();
    let inner = file_decl_blob("longmod", &long_path);
    assert!(
        inner.len() > 255,
        "test precondition: inner blob must exceed the 1-byte prefix"
    );
    let bytes = frame_with_size_indirection(&inner);

    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.len(), 1);
    let modules: Vec<_> = data.modules().collect();
    assert_eq!(modules[0].0.as_str(), "longmod");
    assert_eq!(modules[0].1, long_path);
}

#[test]
fn size_indirection_truncated_inner_yields_framing_error() {
    let inner = bump_blob("m", "f", 0, 1, 1, 1);
    let mut bytes = frame_with_size_indirection(&inner);
    bytes.truncate(bytes.len() - 4); // chop off tail of the actual blob

    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::Framing { detail, .. } => {
            assert!(
                detail.contains("$size") || detail.contains("size2"),
                "expected indirection-truncation error, got: {detail}"
            );
        }
        other => panic!("expected Framing error, got {other:?}"),
    }
}

// ----- truncation / framing errors -----------------------------------

#[test]
fn truncated_after_prefix_yields_framing_error() {
    // Just a 1-byte prefix, no following blob.
    let bytes = vec![10u8];
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::Framing { .. }));
}

#[test]
fn truncated_mid_blob_yields_framing_error() {
    let blob = bump_blob("m", "f", 0, 1, 1, 1);
    let mut bytes = frame_byte_prefix(&blob);
    bytes.truncate(bytes.len() - 1);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::Framing { .. }));
}

#[test]
fn iter_stops_after_first_error() {
    // Valid item then truncation.
    let mut bytes = frame_byte_prefix(&file_decl_blob("m", "/m.erl"));
    bytes.extend_from_slice(&[42u8]); // bogus prefix promising 42 bytes
    let mut iter = erly_trace::cover::parse_iter(&bytes);
    assert!(matches!(iter.next(), Some(Ok(CoverItem::FileDecl { .. }))));
    assert!(matches!(iter.next(), Some(Err(CoverError::Framing { .. }))));
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());
}

#[test]
fn iter_first_item_malformed_yields_err_then_none() {
    // Single malformed item: a bogus one-byte length prefix promising
    // more bytes than the buffer contains. The iterator must yield
    // Some(Err) exactly once, then None on subsequent calls.
    // The prefix byte 42 promises 42 bytes; the buffer holds 3. The
    // iterator must surface a Framing error and then return None forever.
    let bytes: Vec<u8> = vec![42, 1, 2, 3];
    let mut iter = erly_trace::cover::parse_iter(&bytes);
    assert!(matches!(iter.next(), Some(Err(CoverError::Framing { .. }))));
    assert!(iter.next().is_none());
    assert!(iter.next().is_none());
}

// ----- shape errors --------------------------------------------------

#[test]
fn non_tuple_item_yields_invalid_item_shape() {
    // Encode a bare atom; cover never writes this, but the parser
    // must surface InvalidItemShape for it.
    let blob = encode_with_prefix(&Term::Atom(Atom::known("not_a_cover_item")));
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::InvalidItemShape { .. }));
}

#[test]
fn three_tuple_with_wrong_tag_is_invalid() {
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("not_file")),
        Term::Atom(Atom::known("m")),
        path_as_list_term("/m.erl"),
    ]);
    let blob = encode_with_prefix(&term);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidItemShape { detail, .. } => {
            assert!(detail.contains("not_file"), "detail: {detail}");
        }
        other => panic!("expected InvalidItemShape, got {other:?}"),
    }
}

#[test]
fn bump_record_wrong_tag_is_invalid() {
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("notbump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::Integer(0),
        Term::Integer(1),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::Integer(1)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidItemShape { detail, .. } => {
            assert!(detail.contains("notbump"), "detail: {detail}");
        }
        other => panic!("expected InvalidItemShape, got {other:?}"),
    }
}

#[test]
fn bump_record_wrong_arity_is_invalid() {
    // 5-tuple instead of 6-tuple inner.
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::Integer(0),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::Integer(1)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::InvalidItemShape { .. }));
}

#[test]
fn neither_two_nor_three_tuple_is_invalid() {
    // 4-tuple is neither file nor bump shape.
    let term = Term::Tuple(vec![
        Term::Atom(Atom::known("a")),
        Term::Atom(Atom::known("b")),
        Term::Atom(Atom::known("c")),
        Term::Atom(Atom::known("d")),
    ]);
    let blob = encode_with_prefix(&term);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::InvalidItemShape { .. }));
}

#[test]
fn classify_item_rejects_otp26_clause_data_shape() {
    // OTP 26 cover.erl::write_module_data/2 wrote a third
    // `{Module, Clauses}` shape backed by COLLECTION_CLAUSE_TABLE,
    // where Clauses is a proper list of five-field clause rows
    // `{Module, Function, Arity, Clause, Lines}` (OTP-26
    // cover.erl:1986-1991 and :3018-3026). OTP 27 removed both the
    // write and the matching import case; OTP 27+ `cover:import/1`
    // itself crashes with case_clause on these files
    // (do_import_to_table/4 has no arm for the legacy shape).
    // `erly_trace::cover` surfaces a typed error rather than
    // misclassifying the term as a bump-pair whose count failed
    // integer decode.
    let clauses_list = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(Atom::known("m")),
            Term::Atom(Atom::known("f")),
            Term::Integer(0),
            Term::Integer(1),
            Term::Integer(3),
        ])],
        tail: Box::new(Term::Nil),
    };
    let term = Term::Tuple(vec![Term::Atom(Atom::known("some_module")), clauses_list]);
    let blob = encode_with_prefix(&term);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::Otp26ClauseDataNotSupported { item_index } => {
            assert_eq!(item_index, 0);
        }
        other => panic!("expected Otp26ClauseDataNotSupported, got {other:?}"),
    }
}

#[test]
fn atom_led_tuple_with_wrong_clause_shape_is_invalid_item() {
    // The legacy label requires the exact documented shape: a proper
    // list of five-field clause tuples. A list of non-clause terms or
    // an improper list is neither recognized shape and surfaces as
    // the generic invalid-item error.
    let wrong_element = Term::List {
        elements: vec![Term::Atom(Atom::known("hello"))],
        tail: Box::new(Term::Nil),
    };
    let improper = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(Atom::known("m")),
            Term::Atom(Atom::known("f")),
            Term::Integer(0),
            Term::Integer(1),
            Term::Integer(1),
        ])],
        tail: Box::new(Term::Integer(9)),
    };
    for clauses in [wrong_element, improper] {
        let term = Term::Tuple(vec![Term::Atom(Atom::known("m")), clauses]);
        let blob = encode_with_prefix(&term);
        let bytes = frame_byte_prefix(&blob);
        match erly_trace::cover::parse(&bytes).unwrap_err() {
            CoverError::InvalidItemShape { .. } => {}
            other => panic!("expected InvalidItemShape, got {other:?}"),
        }
    }
}

#[test]
fn bump_pair_still_decodes_after_otp26_guard() {
    // Regression guard: the {Atom, _} discriminator added for the
    // OTP 26 clause-data shape must not swallow the canonical
    // bump-pair shape (whose outer first element is a tuple, not
    // an atom).
    let bytes = frame_byte_prefix(&bump_blob("m", "f", 0, 1, 42, 7));
    let data = erly_trace::cover::parse(&bytes).unwrap();
    assert_eq!(data.items().len(), 1);
    match &data.items()[0] {
        CoverItem::Bump(bump) => {
            assert_eq!(bump.module.as_str(), "m");
            assert_eq!(bump.function.as_str(), "f");
            assert_eq!(bump.arity, 0);
            assert_eq!(bump.clause, 1);
            assert_eq!(bump.line, 42);
            assert_eq!(bump.count, 7);
        }
        other => panic!("expected Bump item, got {other:?}"),
    }
}

// ----- integer-overflow surfacing -----------------------------------

#[test]
fn arity_exceeding_u32_max_surfaces_invalid_integer() {
    use erly_etf::{BigInt, Sign};
    // Build a BigInt of u32::MAX + 1 = 4_294_967_296 = 2^32.
    // Little-endian base-256 digits: 0,0,0,0,1.
    let bigint = BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 1],
    };
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::BigInt(bigint), // arity = 2^32 -- exceeds u32::MAX
        Term::Integer(1),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::Integer(1)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidInteger { field, detail } => {
            assert_eq!(field, "bump.arity");
            assert!(detail.contains("u32::MAX"), "detail: {detail}");
        }
        other => panic!("expected InvalidInteger, got {other:?}"),
    }
}

#[test]
fn negative_count_surfaces_invalid_integer() {
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::Integer(0),
        Term::Integer(1),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::Integer(-1)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidInteger { field, .. } => {
            assert_eq!(field, "bump.count");
        }
        other => panic!("expected InvalidInteger, got {other:?}"),
    }
}

#[test]
fn negative_bigint_arity_surfaces_invalid_integer() {
    use erly_etf::{BigInt, Sign};
    // Negative BigInt; sign check in term_to_u64 should reject.
    let bigint = BigInt {
        sign: Sign::Negative,
        digits: vec![1, 0, 0, 0, 1], // value irrelevant; sign is the gate
    };
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::BigInt(bigint),
        Term::Integer(1),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::Integer(1)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidInteger { field, .. } => assert_eq!(field, "bump.arity"),
        other => panic!("expected InvalidInteger, got {other:?}"),
    }
}

#[test]
fn count_above_u32_max_decodes() {
    use erly_etf::{BigInt, Sign};
    // Long-running workloads legitimately exceed u32::MAX counts
    // (Bump.count is u64); a BigInt count of 2^32 must decode
    // successfully rather than surfacing as an overflow error.
    let bigint = BigInt {
        sign: Sign::Positive,
        digits: vec![0, 0, 0, 0, 1], // 2^32
    };
    let inner = Term::Tuple(vec![
        Term::Atom(Atom::known("bump")),
        Term::Atom(Atom::known("m")),
        Term::Atom(Atom::known("f")),
        Term::Integer(0),
        Term::Integer(1),
        Term::Integer(1),
    ]);
    let outer = Term::Tuple(vec![inner, Term::BigInt(bigint)]);
    let blob = encode_with_prefix(&outer);
    let bytes = frame_byte_prefix(&blob);
    let data = erly_trace::cover::parse(&bytes).unwrap();
    let bumps: Vec<_> = data.bumps().collect();
    assert_eq!(bumps[0].count, u64::from(u32::MAX) + 1);
}

// ----- $size indirection: malformed wrapper --------------------------

#[test]
fn size_indirection_with_non_integer_size_yields_framing_error() {
    // Build an outer `{'$size', not_an_int}` wrapper followed by some
    // bytes; the parser must surface a Framing error attributing the
    // offset to the prefix, not to a fabricated `0`.
    let bogus_wrapper = Term::Tuple(vec![
        Term::Atom(Atom::known("$size")),
        Term::Atom(Atom::known("definitely_not_an_integer")),
    ]);
    let outer_blob = encode_with_prefix(&bogus_wrapper);
    assert!(outer_blob.len() <= 255);
    let mut bytes = Vec::new();
    bytes.push(outer_blob.len() as u8);
    bytes.extend_from_slice(&outer_blob);
    // Trailing bytes (will not be consumed because the wrapper fails
    // before we read past it).
    bytes.extend_from_slice(&[0xff; 4]);

    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::Framing { offset, detail } => {
            assert_eq!(offset, 0, "offset should point at the prefix");
            assert!(detail.contains("$size"), "detail: {detail}");
        }
        other => panic!("expected Framing, got {other:?}"),
    }
}

#[test]
fn dollar_size_lookalike_atom_is_invalid_item_not_clause_data() {
    // A 2-tuple whose first element is the atom `$size_other` (not
    // `$size`) must NOT be treated as an indirection wrapper. It is
    // also not the OTP 26 clause-data shape: its second element is an
    // integer, not a clauses list. The classifier surfaces the generic
    // invalid-item error for it instead of the legacy-data label.
    let lookalike = Term::Tuple(vec![
        Term::Atom(Atom::known("$size_other")),
        Term::Integer(42),
    ]);
    let blob = encode_with_prefix(&lookalike);
    let bytes = frame_byte_prefix(&blob);

    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::InvalidItemShape { detail, .. } => {
            assert!(
                detail.contains("neither a clauses list"),
                "detail: {detail}"
            );
        }
        other => panic!("expected InvalidItemShape, got {other:?}"),
    }
}

#[test]
fn atom_led_tuple_with_list_tail_is_still_otp26_clause_data() {
    // The clauses-list tail is what identifies the legacy shape; an
    // atom-led 2-tuple keeps the typed Otp26ClauseDataNotSupported
    // error when the tail really is a list of clause rows (including
    // an empty one).
    for tail in [
        Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("m")),
                Term::Atom(Atom::known("f")),
                Term::Integer(0),
                Term::Integer(1),
                Term::Integer(3),
            ])],
            tail: Box::new(Term::Nil),
        },
        Term::Nil,
    ] {
        let term = Term::Tuple(vec![Term::Atom(Atom::known("some_module")), tail]);
        let blob = encode_with_prefix(&term);
        let bytes = frame_byte_prefix(&blob);
        match erly_trace::cover::parse(&bytes).unwrap_err() {
            CoverError::Otp26ClauseDataNotSupported { .. } => {}
            other => panic!("expected Otp26ClauseDataNotSupported, got {other:?}"),
        }
    }
}

// ----- ETF errors ----------------------------------------------------

#[test]
fn malformed_etf_blob_yields_etf_error() {
    // 1-byte prefix promising 5 bytes, but the bytes are not valid
    // ETF (no 131 version byte, garbage payload).
    let bytes = vec![5u8, 0xff, 0xff, 0xff, 0xff, 0xff];
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    assert!(matches!(err, CoverError::Etf { item_index: 0, .. }));
}

#[test]
fn item_index_increments_across_items() {
    // First item OK, second has bogus ETF.
    let mut bytes = frame_byte_prefix(&file_decl_blob("m", "/m.erl"));
    bytes.extend_from_slice(&[3u8, 0xff, 0xff, 0xff]); // bad ETF
    let err = erly_trace::cover::parse(&bytes).unwrap_err();
    match err {
        CoverError::Etf { item_index, .. } => assert_eq!(item_index, 1),
        other => panic!("expected Etf, got {other:?}"),
    }
}

// ----- from_items constructor contract -------------------------------

#[test]
fn from_items_empty_has_no_path_and_no_items() {
    let data = CoverData::from_items(vec![]);
    assert!(data.path().is_none());
    assert_eq!(data.items(), &[]);
    assert_eq!(data.len(), 0);
    assert!(data.is_empty());
    assert_eq!(data.modules().count(), 0);
    assert_eq!(data.bumps().count(), 0);
}

#[test]
fn from_items_preserves_order_and_drives_iterators() {
    let items = vec![
        CoverItem::FileDecl {
            module: Atom::known("mod_a"),
            source_path: "src/mod_a.erl".to_string(),
        },
        CoverItem::Bump(Bump {
            module: Atom::known("mod_a"),
            function: Atom::known("f"),
            arity: 0,
            clause: 1,
            line: 10,
            count: 3,
        }),
        CoverItem::FileDecl {
            module: Atom::known("mod_b"),
            source_path: "src/mod_b.erl".to_string(),
        },
    ];
    let data = CoverData::from_items(items.clone());

    assert!(data.path().is_none());
    assert_eq!(data.items(), items.as_slice());

    let modules: Vec<_> = data.modules().map(|(m, p)| (m.as_str(), p)).collect();
    assert_eq!(
        modules,
        vec![("mod_a", "src/mod_a.erl"), ("mod_b", "src/mod_b.erl")]
    );

    let bumps: Vec<_> = data.bumps().map(|b| b.count).collect();
    assert_eq!(bumps, vec![3]);
}

// ----- proptest: panic-freeness --------------------------------------

mod prop {
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 1024,
            ..ProptestConfig::default()
        })]

        /// Arbitrary bytes never panic in `parse_iter` and the
        /// iterator always terminates.
        #[test]
        fn parse_iter_does_not_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let mut iter = erly_trace::cover::parse_iter(&bytes);
            // Bound the loop in case of a runaway iterator (we expect
            // the parser to terminate naturally, but the bound stops
            // a buggy implementation from hanging the suite).
            for _ in 0..1024 {
                if iter.next().is_none() {
                    return Ok(());
                }
            }
            prop_assert!(false, "iterator did not terminate within 1024 items");
        }

        /// `parse` either returns Ok or a typed CoverError; never
        /// panics.
        #[test]
        fn parse_does_not_panic(bytes in prop::collection::vec(any::<u8>(), 0..512)) {
            let _ = erly_trace::cover::parse(&bytes);
        }
    }
}
