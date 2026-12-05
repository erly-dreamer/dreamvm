// Property tests for erly_symbols::Atom.

use erly_symbols::{Atom, AtomError};
use proptest::prelude::*;

// UTF-8 round-trip: any String up to 255 chars constructs successfully
// and as_bytes() returns the original UTF-8 bytes.
proptest! {
    #[test]
    fn utf8_roundtrip(s in "(?s).{0,255}") {
        // The `(?s)` flag makes `.` match every char, line feeds
        // included, so the generator covers the full 255-char domain.
        let original = s.as_bytes().to_vec();
        let atom = Atom::from_utf8(&original)
            .expect("valid UTF-8 within cap must succeed");
        prop_assert_eq!(atom.as_bytes(), original.as_slice());
        prop_assert_eq!(atom.as_str(), s.as_str());
    }
}

// Latin-1 round-trip: any byte vec of length 0..=255 constructs
// successfully and as_bytes() returns the latin-1-decoded UTF-8 bytes.
proptest! {
    #[test]
    fn latin1_roundtrip(bytes in proptest::collection::vec(any::<u8>(), 0..=255usize)) {
        let atom = Atom::from_latin1(&bytes)
            .expect("any byte vec up to 255 must succeed from_latin1");
        // The expected string is what latin-1 decoding produces.
        let expected: String = bytes.iter().map(|&b| b as char).collect();
        prop_assert_eq!(atom.as_bytes(), expected.as_bytes());
        prop_assert_eq!(atom.as_str(), expected.as_str());
    }
}

// Length-cap rejection: 256-char atoms must return TooLong from all
// three constructors.
proptest! {
    #[test]
    fn length_cap_from_utf8(s in ".{256,512}") {
        // Only attempt the call if the string has more than 255 chars
        // (the regex guarantees it, but double-check for clarity).
        if s.chars().count() > 255 {
            let result = Atom::from_utf8(s.as_bytes());
            prop_assert_eq!(result, Err(AtomError::TooLong));
        }
    }
}

#[test]
fn length_cap_from_latin1_at_boundary() {
    // Exactly 255 bytes: OK.
    let ok_bytes: Vec<u8> = vec![b'a'; 255];
    assert!(Atom::from_latin1(&ok_bytes).is_ok());

    // The maximum-width latin-1 case expands to exactly 510 UTF-8 bytes.
    let max_width = vec![0xff; 255];
    let atom = Atom::from_latin1(&max_width).expect("255 latin-1 bytes fit the cap");
    assert_eq!(atom.as_bytes(), [0xc3, 0xbf].repeat(255));

    // 256 bytes: TooLong.
    let too_long: Vec<u8> = vec![b'a'; 256];
    assert_eq!(Atom::from_latin1(&too_long), Err(AtomError::TooLong));
}

#[test]
fn length_cap_from_str_at_boundary() {
    // 255 ASCII chars: OK.
    let ok: String = "a".repeat(255);
    assert!(ok.parse::<Atom>().is_ok());

    // 256 ASCII chars: TooLong.
    let too_long: String = "a".repeat(256);
    assert_eq!(too_long.parse::<Atom>(), Err(AtomError::TooLong));
}

// Invalid UTF-8 bytes return InvalidUtf8 from from_utf8.
proptest! {
    #[test]
    fn invalid_utf8_rejected(bytes in proptest::collection::vec(any::<u8>(), 1..=200usize)
        .prop_filter("must not be valid UTF-8", |v| std::str::from_utf8(v).is_err()))
    {
        let result = Atom::from_utf8(&bytes);
        prop_assert_eq!(result, Err(AtomError::InvalidUtf8));
    }
}

// Multibyte atoms still enforce the character cap when their byte length
// exceeds it.
#[test]
fn length_cap_multibyte_from_utf8_and_str() {
    // U+00E9 (e-acute) encodes as 2 UTF-8 bytes but is 1 char.
    // 256 of them = 512 bytes but 256 chars -> TooLong.
    let s: String = "\u{00e9}".repeat(256);
    assert_eq!(Atom::from_utf8(s.as_bytes()), Err(AtomError::TooLong));
    assert_eq!(s.parse::<Atom>(), Err(AtomError::TooLong));

    // 255 of them = 510 bytes but 255 chars -> OK.
    let s_ok: String = "\u{00e9}".repeat(255);
    assert!(Atom::from_utf8(s_ok.as_bytes()).is_ok());
    assert!(s_ok.parse::<Atom>().is_ok());
}

// from_str round-trip for arbitrary valid strings up to 255 chars.
proptest! {
    #[test]
    fn from_str_roundtrip(s in "(?s).{0,255}") {
        let atom: Atom = s.parse().expect("valid string within cap must parse");
        prop_assert_eq!(atom.as_str(), s.as_str());
    }
}

// Display matches as_str.
#[test]
fn display_equals_as_str() {
    let atom: Atom = "gen_server".parse().unwrap();
    assert_eq!(format!("{atom}"), atom.as_str());
}

// Clone is cheap and content-equal.
#[test]
fn clone_is_content_equal() {
    let a: Atom = "hello".parse().unwrap();
    let b = a.clone();
    assert_eq!(a, b);
}

// Equality is content-based, not pointer-based.
#[test]
fn equality_is_content_based() {
    let a = Atom::from_utf8(b"foo").unwrap();
    let b = Atom::from_utf8(b"foo").unwrap();
    // Independently constructed values; "foo" is short enough to store
    // inline, and equality ignores the backing representation.
    assert_eq!(a, b);
    assert_eq!(a.as_str(), b.as_str());
}
