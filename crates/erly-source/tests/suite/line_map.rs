//! `LineMap` unit tests: round-trips, edge cases, and documented behaviour.
//!
//! - Empty source.
//! - Source with no trailing newline.
//! - Multi-line source with various column positions.
//! - Round-trip: `lc -> offset -> lc` equality.

use erly_source::{ByteRange, LineColumn, LineMap};

// --- Basic construction and line_column ---

#[test]
fn empty_source_has_one_line() {
    let map = LineMap::new("");
    // Offset 0 in an empty file is line 1, column 1.
    let lc = map.line_column(0);
    assert_eq!(lc, LineColumn { line: 1, column: 1 });
}

#[test]
fn single_line_no_newline() {
    let source = "hello";
    let map = LineMap::new(source);
    // 'h' is at offset 0: line 1, col 1.
    assert_eq!(map.line_column(0), LineColumn { line: 1, column: 1 });
    // 'o' is at offset 4: line 1, col 5.
    assert_eq!(map.line_column(4), LineColumn { line: 1, column: 5 });
}

#[test]
fn single_line_with_newline() {
    let source = "hello\n";
    let map = LineMap::new(source);
    assert_eq!(map.line_column(0), LineColumn { line: 1, column: 1 });
    // The newline itself is on line 1.
    assert_eq!(map.line_column(5), LineColumn { line: 1, column: 6 });
}

#[test]
fn multi_line_positions() {
    let source = "abc\nde\nf";
    //            0123 456 7
    let map = LineMap::new(source);
    // Line 1: "abc\n" -- chars 0-3
    assert_eq!(map.line_column(0), LineColumn { line: 1, column: 1 });
    assert_eq!(map.line_column(2), LineColumn { line: 1, column: 3 });
    // Line 2: "de\n" -- chars 4-6
    assert_eq!(map.line_column(4), LineColumn { line: 2, column: 1 });
    assert_eq!(map.line_column(5), LineColumn { line: 2, column: 2 });
    // Line 3: "f" -- char 7
    assert_eq!(map.line_column(7), LineColumn { line: 3, column: 1 });
}

#[test]
fn multi_line_no_trailing_newline() {
    let source = "foo\nbar";
    //            012 3456
    let map = LineMap::new(source);
    assert_eq!(map.line_column(4), LineColumn { line: 2, column: 1 });
    assert_eq!(map.line_column(6), LineColumn { line: 2, column: 3 });
}

// --- range ---

#[test]
fn range_spans_two_lines() {
    let source = "hello\nworld\n";
    //            0123456789...
    // h=0,e=1,l=2,l=3,o=4,\n=5,w=6,o=7,r=8,l=9,d=10,\n=11
    let map = LineMap::new(source);
    // span [1, 8): start='e' (line 1, col 2), end='r' (line 2, col 3).
    let (start_lc, end_lc) = map.range(ByteRange { start: 1, end: 8 });
    assert_eq!(start_lc, LineColumn { line: 1, column: 2 });
    assert_eq!(end_lc, LineColumn { line: 2, column: 3 });
}

// --- offset (round-trip) ---

#[test]
fn roundtrip_lc_to_offset_to_lc() {
    let source = "one\ntwo\nthree\n";
    let map = LineMap::new(source);
    // Check round-trip for every valid byte offset.
    for i in 0..source.len() as u32 {
        let lc = map.line_column(i);
        let back = map.offset(lc);
        assert_eq!(
            back,
            Some(i),
            "round-trip failed at offset {i}: lc={lc:?}, offset back={back:?}"
        );
    }
}

#[test]
fn offset_returns_none_for_zero_line() {
    let map = LineMap::new("hello");
    assert_eq!(map.offset(LineColumn { line: 0, column: 1 }), None);
}

#[test]
fn offset_returns_none_for_zero_column() {
    let map = LineMap::new("hello");
    assert_eq!(map.offset(LineColumn { line: 1, column: 0 }), None);
}

#[test]
fn offset_returns_none_for_line_past_end() {
    let map = LineMap::new("hello");
    // Only 1 line; line 2 does not exist.
    assert_eq!(map.offset(LineColumn { line: 2, column: 1 }), None);
}

#[test]
fn offset_returns_none_for_column_past_end() {
    let source = "abc\ndef";
    let map = LineMap::new(source);
    // Line 1 is "abc\n" (4 bytes including newline).
    // Column 5 would be past the newline, on a different line -- invalid.
    assert_eq!(map.offset(LineColumn { line: 1, column: 5 }), None);
}

#[test]
fn offset_empty_source_line1_col1() {
    let map = LineMap::new("");
    // The empty file has no bytes; line 1, col 1 would be offset 0, but that is
    // past the end of the source. Returning Some(0) is consistent behaviour
    // (offset 0 is where you would insert into an empty file).
    //
    // Contract: `LineMap::offset(line=1, column=1)` on an empty source returns
    // `Some(0)` -- the insertion point at the start of the file.
    // The implementation returns Some(0) -- verify that contract.
    assert_eq!(map.offset(LineColumn { line: 1, column: 1 }), Some(0));
}

#[test]
fn offset_past_last_line_returns_none() {
    // Single-line source "abc" (3 bytes, no trailing newline).
    // The only valid columns on line 1 are 1, 2, 3 (bytes 0, 1, 2).
    // Column 4 and beyond are past the source content and must return None.
    let lm = LineMap::new("abc");
    assert_eq!(
        lm.offset(LineColumn {
            line: 1,
            column: 100
        }),
        None
    );
    assert_eq!(lm.offset(LineColumn { line: 1, column: 4 }), None); // past the 3-byte content
    assert_eq!(lm.offset(LineColumn { line: 1, column: 3 }), Some(2));
}

// ---------------------------------------------------------------------------
// Saturating column arithmetic (overflow guard)
// ---------------------------------------------------------------------------

/// `line_column` with offset == `u32::MAX` on a non-empty single-line source
/// must not panic in debug mode or wrap in release mode.
///
/// The column is `offset - line_starts[0] + 1`. When `line_starts[0] == 0`
/// and `offset == u32::MAX`, the subtraction is `u32::MAX` and adding 1
/// overflows without `saturating_add`. The expected result is
/// `column = u32::MAX` (clamped at saturation).
#[test]
fn line_column_at_u32_max_does_not_panic() {
    // A single-line source of arbitrary content; the map only cares about
    // where newlines appear, not whether `offset` is within `total_bytes`.
    let map = LineMap::new("hello");
    let lc = map.line_column(u32::MAX);
    // line must be 1 (only one line).
    assert_eq!(lc.line, 1);
    // column must be u32::MAX (saturating_add(1) on u32::MAX yields u32::MAX).
    assert_eq!(lc.column, u32::MAX);
}

#[test]
fn offset_large_column_does_not_wrap() {
    let map = LineMap::new("a\nb");
    assert_eq!(
        map.offset(LineColumn {
            line: 2,
            column: u32::MAX
        }),
        None
    );
}
