//! The term-shape accessors read integer *values*, not ETF storage forms.
//!
//! An encoder may write an integer in a wider tag than it needs: `1` as a
//! nine-digit `SMALL_BIG_EXT`, or zero with a negative sign byte.
//! `binary_to_term/1` reads every such form as the value it spells, so the
//! accessors must too. Each input below is the ETF bytes given to
//! `binary_to_term/1` on the pinned OTP, and each expected value is what it
//! returned.

use erly_etf::{decode_string, decode_with_prefix, term_to_i64, term_to_u64};

/// `1` as `SMALL_BIG_EXT` with nine digits; OTP reads `1`.
const ONE_WITH_HIGH_ZEROS: &[u8] = &[131, 110, 9, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
/// Zero with a negative sign byte; OTP reads `0`.
const NEGATIVE_ZERO: &[u8] = &[131, 110, 1, 1, 0];
/// `-1` with nine digits; OTP reads `-1`.
const MINUS_ONE_WITH_HIGH_ZEROS: &[u8] = &[131, 110, 9, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0];
/// `[104,105]` with each element a one-digit `SMALL_BIG_EXT`; OTP reads
/// `"hi"`.
const CHARLIST_OF_BIGNUMS: &[u8] = &[131, 108, 0, 0, 0, 2, 110, 1, 0, 104, 110, 2, 0, 105, 0, 106];

#[test]
fn non_minimal_integers_read_as_their_value() {
    let one = decode_with_prefix(ONE_WITH_HIGH_ZEROS).unwrap();
    assert_eq!(term_to_u64(&one), Some(1));
    assert_eq!(term_to_i64(&one), Some(1));

    let zero = decode_with_prefix(NEGATIVE_ZERO).unwrap();
    assert_eq!(term_to_u64(&zero), Some(0));
    assert_eq!(term_to_i64(&zero), Some(0));

    let minus_one = decode_with_prefix(MINUS_ONE_WITH_HIGH_ZEROS).unwrap();
    assert_eq!(term_to_u64(&minus_one), None);
    assert_eq!(term_to_i64(&minus_one), Some(-1));
}

#[test]
fn a_charlist_reads_its_element_values() {
    let list = decode_with_prefix(CHARLIST_OF_BIGNUMS).unwrap();
    assert_eq!(decode_string(&list).as_deref(), Ok("hi"));
}

fn list(elements: Vec<erly_etf::Term>, tail: erly_etf::Term) -> erly_etf::Term {
    erly_etf::Term::List {
        elements,
        tail: Box::new(tail),
    }
}

#[test]
fn a_charlist_built_in_segments_reads_through_its_tails() {
    use erly_etf::Term;

    // `Term::List` permits a Rust-built list to continue in a list tail.
    let segmented = list(
        vec![Term::SmallInteger(104)],
        list(vec![Term::SmallInteger(105)], Term::Nil),
    );
    assert_eq!(decode_string(&segmented).as_deref(), Ok("hi"));

    // An improper tail after a segment is still malformed.
    let improper = list(
        vec![Term::SmallInteger(104)],
        list(vec![Term::SmallInteger(105)], Term::SmallInteger(0)),
    );
    assert!(decode_string(&improper).is_err());

    // A borrowed slice cannot span segments, so the slice accessor refuses.
    assert!(erly_etf::expect_list_ref(&segmented).is_err());
}

#[test]
fn a_bitbinary_descriptor_renders_wide_byte_counts() {
    // A descriptor is a public value: a hand-built byte count of
    // usize::MAX must render its widened bit total instead of
    // overflowing the usize arithmetic.
    use std::fmt::Write as _;
    let descriptor = erly_etf::TermDescription::BitBinary {
        bytes: usize::MAX,
        bits_in_last_byte: 8,
    };
    let expected = ((usize::MAX as u128) - 1) * 8 + 8;
    let mut rendered = String::new();
    write!(&mut rendered, "{descriptor}").unwrap();
    assert_eq!(rendered, format!("bitbinary({expected}b)"));
}
