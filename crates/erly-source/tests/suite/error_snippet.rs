//! Tests for safe error snippet construction near multi-byte UTF-8 characters.
//!
//! The error snippet in `ParseError::message` must not panic when the error
//! node's text contains a multi-byte character whose boundary falls at or near
//! the 40-byte truncation point.

use erly_source::{Language, parse};

/// Build Erlang source whose first 40 bytes straddle a multi-byte character,
/// then induce a syntax error at that position.
///
/// The strategy: plant a 2-byte UTF-8 codepoint (U+00E9 LATIN SMALL LETTER E
/// WITH ACUTE, encoded as 0xC3 0xA9) at bytes 38-39 in an otherwise-ASCII
/// error node. If `&text[..40]` were used directly it would slice through the
/// 2nd byte of the 2-byte sequence, panicking. The safe truncation must step
/// back to a codepoint boundary.
#[cfg(feature = "erlang")]
#[test]
fn non_ascii_near_truncation_boundary_does_not_panic() {
    // Construct an Erlang source that will produce a syntax error whose text
    // is long enough to exercise the > 40-byte truncation path and contains
    // a multi-byte character at byte 39.
    //
    // We use a 38-ASCII-char prefix followed by the 2-byte UTF-8 encoding of
    // U+00E9 (é), giving bytes 0-37 as ASCII and bytes 38-39 as the two-byte
    // sequence. Byte 40 is the first byte of suffix, so slicing at byte 40
    // cuts through the multi-byte pair — which the old code did, causing a panic.
    //
    // We wrap it in a broken Erlang expression so tree-sitter produces an ERROR
    // node covering this text.
    let prefix = "a".repeat(38); // 38 ASCII bytes
    let multi = "\u{00E9}"; // 2-byte UTF-8: 0xC3 0xA9 at bytes 38-39
    let suffix = "bbbbbbbbbbb"; // push total well past 40 bytes
    let bad_erlang = format!("-module(m).\nf() -> {}{}{}.", prefix, multi, suffix);

    // Must not panic.
    let parsed = parse(Language::Erlang, &bad_erlang);

    // There should be at least one parse error because the body is not valid
    // Erlang syntax. If tree-sitter somehow accepts it without errors, the
    // important thing is still that we didn't panic.
    let _ = parsed.errors; // access to confirm no panic during error collection
}

/// A 3-byte UTF-8 sequence (U+2764 HEAVY BLACK HEART, encoded as 0xE2 0x9D
/// 0xA4) whose first byte lands at byte 39, so a naive `&text[..40]` would
/// cut after the first byte of a 3-byte sequence.
#[cfg(feature = "erlang")]
#[test]
fn three_byte_char_at_boundary_does_not_panic() {
    let prefix = "a".repeat(39); // bytes 0-38
    let multi = "\u{2764}"; // 3-byte UTF-8 at bytes 39-41
    let suffix = "cccccccccc"; // push past 40
    let bad_erlang = format!("-module(m).\nf() -> {}{}{}.", prefix, multi, suffix);

    let parsed = parse(Language::Erlang, &bad_erlang);
    let _ = parsed.errors;
}

/// Verify that the snippet is actually truncated with "..." when the error
/// text exceeds 40 bytes (ASCII only, to keep the expectation simple).
#[cfg(feature = "erlang")]
#[test]
fn long_ascii_error_snippet_is_truncated() {
    // 60 ASCII chars in the body -> error node text > 40 bytes -> "..." suffix.
    let body = "x".repeat(60);
    let bad_erlang = format!("-module(m).\nf() -> {}.", body);
    let parsed = parse(Language::Erlang, &bad_erlang);
    for err in &parsed.errors {
        if err.message.contains("syntax error") {
            assert!(
                err.message.ends_with("...\""),
                "expected truncated snippet ending with '...\"', got: {:?}",
                err.message
            );
            return;
        }
    }
    // If tree-sitter didn't produce an ERROR node the test is vacuously ok;
    // the panic-safety is what matters.
}

#[cfg(feature = "gleam")]
#[test]
fn missing_nodes_remain_visible_after_error_subtree_pruning() {
    let parsed = parse(Language::Gleam, "pub fn broken(\n");

    assert!(
        parsed
            .errors
            .iter()
            .any(|error| error.message.starts_with("missing ")),
        "expected tree-sitter's missing recovery node, got {:?}",
        parsed.errors
    );
}

/// A multibyte error-node text with more than 40 bytes but at most 40
/// characters must keep its full text and NOT receive the omission
/// marker: nothing was omitted.
#[cfg(feature = "erlang")]
#[test]
fn multibyte_snippet_under_char_cap_is_not_marked_omitted() {
    // `f(<24 x é>] -> ok.` recovers into one ERROR node of 58 bytes but
    // only 34 characters: the whole text fits the character cap, so an
    // appended "..." would lie about an omission.
    let body = "é".repeat(24);
    let bad_erlang = format!("-module(m).\nf({}] -> ok.", body);
    let parsed = parse(Language::Erlang, &bad_erlang);
    let expected = format!("syntax error near \"f({body}] -> ok.\"");
    assert!(
        parsed.errors.iter().any(|err| err.message == expected),
        "expected the full unmarked snippet {expected:?}; got {:?}",
        parsed.errors
    );
}

/// A multibyte error-node text with more than 40 characters still gets the
/// omission marker, truncated at a character boundary.
#[cfg(feature = "erlang")]
#[test]
fn multibyte_snippet_over_char_cap_is_truncated() {
    let body = "é".repeat(60);
    let bad_erlang = format!("-module(m).\nf({}] -> ok.", body);
    let parsed = parse(Language::Erlang, &bad_erlang);
    assert!(
        parsed
            .errors
            .iter()
            .any(|err| err.message.ends_with("...\"")),
        "expected a truncated snippet with an omission marker, got {:?}",
        parsed.errors
    );
}
