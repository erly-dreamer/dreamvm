//! `ByteRange` predicate tests: half-open overlap semantics, including
//! empty (zero-width) ranges from tree-sitter's missing-token recovery.

use erly_source::ByteRange;

fn range(start: u32, end: u32) -> ByteRange {
    ByteRange { start, end }
}

#[test]
fn overlapping_ranges_share_bytes() {
    assert!(range(0, 10).overlaps(range(5, 15)));
    assert!(range(5, 15).overlaps(range(0, 10)));
    assert!(range(0, 10).overlaps(range(0, 10)));
    assert!(range(0, 10).overlaps(range(9, 10)));
}

#[test]
fn adjacent_and_disjoint_ranges_do_not_overlap() {
    // Half-open intervals: [0,5) and [5,10) share no byte.
    assert!(!range(0, 5).overlaps(range(5, 10)));
    assert!(!range(0, 5).overlaps(range(6, 10)));
    assert!(!range(5, 10).overlaps(range(0, 5)));
}

#[test]
fn empty_range_inside_another_shares_no_bytes() {
    // Tree-sitter's missing-token recovery publishes zero-width spans; an
    // empty range shares no byte even when nested.
    assert!(!range(5, 5).overlaps(range(0, 10)));
    assert!(!range(0, 10).overlaps(range(5, 5)));
}

#[test]
fn two_empty_ranges_never_overlap() {
    assert!(!range(5, 5).overlaps(range(5, 5)));
    assert!(!range(5, 5).overlaps(range(6, 6)));
}

#[test]
fn contains_vs_overlaps_boundary() {
    // contains rejects every offset for an empty range, so overlaps must
    // reject containment questions about it too.
    let empty = range(5, 5);
    assert!(!empty.contains(5));
    assert!(!range(0, 10).contains(10));
    assert!(!range(0, 10).overlaps(range(10, 11)));
}
