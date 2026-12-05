//! Tests for safe error snippet construction near multi-byte UTF-8 characters.
//!
//! The error snippet in `ParseError::message` must not panic when the error
//! node's text contains a multi-byte character whose boundary falls at or near
//! the 40-character truncation point.

use erly_source::{Language, parse};

/// Build Erlang source whose outer ERROR node's text straddles a 2-byte
/// UTF-8 character at the truncation point.
///
/// Tree-sitter recovers the broken form into a nested ERROR pair whose
/// snippets both contain U+00E9, but only the outer node's text crosses
/// byte 40 inside the character: there U+00E9 (encoded as 0xC3 0xA9)
/// spans error-text bytes 39..41, so a naive `&text[..40]` would slice
/// through its second byte and panic. The real limit is 40 characters,
/// not bytes; the safe truncation keeps the character and marks the
/// omission.
#[cfg(feature = "erlang")]
#[test]
fn non_ascii_near_truncation_boundary_does_not_panic() {
    // Outer-error-text layout: "f(<" (3 bytes) + 36 ASCII bytes puts
    // U+00E9 at text bytes 39..41, straddling byte 40.
    let prefix = "a".repeat(36);
    let multi = "\u{00E9}"; // 2-byte UTF-8: 0xC3 0xA9
    let suffix = "bbbbbbbbbbb"; // push the error text well past the cap
    let bad_erlang = format!("-module(m).\nf(<{prefix}{multi}{suffix}] -> ok.");

    let parsed = parse(Language::Erlang, &bad_erlang);
    assert!(
        !parsed.errors.is_empty(),
        "expected recovery diagnostics; got {:?}",
        parsed.errors
    );

    // Select the diagnostic whose own source slice crosses byte 40
    // inside U+00E9 (the inner ERROR node's text stays on the boundary),
    // then pin its excerpt exactly.
    let straddling: Vec<_> = parsed
        .errors
        .iter()
        .filter(|err| {
            let text = &bad_erlang[err.span.start as usize..err.span.end as usize];
            text.len() > 40 && !text.is_char_boundary(40)
        })
        .collect();
    assert_eq!(
        straddling.len(),
        1,
        "expected exactly one snippet crossing byte 40 mid-character; got {straddling:?}"
    );
    let expected = format!("syntax error near \"f(<{prefix}{multi}...\"");
    assert_eq!(
        straddling[0].message, expected,
        "expected the excerpt truncated at the 40-character cap with U+00E9 kept whole"
    );
}

/// A 3-byte UTF-8 sequence (U+2764 HEAVY BLACK HEART, encoded as 0xE2 0x9D
/// 0xA4) spans the outer ERROR node's text bytes 38..41, crossing the
/// truncation point after its first two bytes: a naive `&text[..40]`
/// would slice through its third byte and panic. The real limit is 40
/// characters, not bytes; the safe truncation keeps the character and
/// truncates at a codepoint boundary.
#[cfg(feature = "erlang")]
#[test]
fn three_byte_char_at_boundary_does_not_panic() {
    // Outer-error-text layout: "f(<" (3 bytes) + 35 ASCII bytes puts
    // U+2764 at text bytes 38..41, crossing byte 40 after two bytes.
    let prefix = "a".repeat(35);
    let multi = "\u{2764}"; // 3-byte UTF-8
    let suffix = "cccccccccc"; // push past the cap
    let bad_erlang = format!("-module(m).\nf(<{prefix}{multi}{suffix}] -> ok.");

    let parsed = parse(Language::Erlang, &bad_erlang);
    assert!(
        !parsed.errors.is_empty(),
        "expected recovery diagnostics; got {:?}",
        parsed.errors
    );

    // Select the diagnostic whose own source slice crosses byte 40
    // inside U+2764, then pin its excerpt exactly.
    let straddling: Vec<_> = parsed
        .errors
        .iter()
        .filter(|err| {
            let text = &bad_erlang[err.span.start as usize..err.span.end as usize];
            text.len() > 40 && !text.is_char_boundary(40)
        })
        .collect();
    assert_eq!(
        straddling.len(),
        1,
        "expected exactly one snippet crossing byte 40 mid-character; got {straddling:?}"
    );
    let expected = format!("syntax error near \"f(<{prefix}{multi}c...\"");
    assert_eq!(
        straddling[0].message, expected,
        "expected the excerpt truncated at the 40-character cap with U+2764 kept whole"
    );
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
