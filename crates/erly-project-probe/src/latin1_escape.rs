//! Decoder for rebar3's `\x{NNNN}` Latin-1 escape sequences.
//!
//! rebar3's Erlang VM runs in Latin-1 IO mode and emits box-drawing
//! characters (e.g. U+2514, U+2500, U+251C, U+2502) as literal ASCII escape
//! sequences of the form `\x{NNNN}` rather than real UTF-8 bytes.
//!
//! This module decodes those sequences to their corresponding UTF-8 code
//! points. Sequences that cannot be decoded (malformed hex, code point outside
//! U+0000..=U+10FFFF, lone surrogates) are passed through verbatim, so the
//! parser never panics on unexpected input.

/// Decode all `\x{NNNN}` escape sequences in `input` to their UTF-8
/// representations. Any sequence that cannot be decoded is emitted verbatim
/// (byte-for-byte).
pub fn decode_latin1_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        // Look for `\x{`
        if bytes[i] == b'\\' && i + 2 < bytes.len() && bytes[i + 1] == b'x' && bytes[i + 2] == b'{'
        {
            // Find closing `}`
            if let Some(close) = bytes[i + 3..].iter().position(|&b| b == b'}') {
                let hex_start = i + 3;
                let hex_end = hex_start + close;
                // Safety: all bytes in a valid `\x{...}` are ASCII
                let hex_str = &input[hex_start..hex_end];
                if let Ok(code_point) = u32::from_str_radix(hex_str, 16)
                    && let Some(ch) = char::from_u32(code_point)
                {
                    out.push(ch);
                    i = hex_end + 1; // skip past `}`
                    continue;
                }
                // Malformed or non-scalar: emit the raw escape verbatim
                out.push_str(&input[i..hex_end + 1]);
                i = hex_end + 1;
                continue;
            }
        }
        // Ordinary text: copy through to the next backslash in one go.
        // `\` is ASCII, so its offset is always a char boundary and the
        // slice is valid however many multi-byte characters it spans.
        // Scanning from `i + 1` matters for the case where `bytes[i]` is
        // itself a backslash that did not open a valid escape: that one
        // is copied verbatim with the run that follows it.
        let next_escape = bytes[i + 1..]
            .iter()
            .position(|&b| b == b'\\')
            .map_or(bytes.len(), |p| i + 1 + p);
        out.push_str(&input[i..next_escape]);
        i = next_escape;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tee_char_decoded() {
        // \x{251C} is U+251C BOX DRAWINGS LIGHT VERTICAL AND RIGHT (├)
        assert_eq!(decode_latin1_escapes(r"\x{251C}"), "├");
    }

    #[test]
    fn horizontal_bar_decoded() {
        // \x{2500} is U+2500 BOX DRAWINGS LIGHT HORIZONTAL (─)
        assert_eq!(decode_latin1_escapes(r"\x{2500}"), "─");
    }

    #[test]
    fn corner_decoded() {
        // \x{2514} is U+2514 BOX DRAWINGS LIGHT UP AND RIGHT (└)
        assert_eq!(decode_latin1_escapes(r"\x{2514}"), "└");
    }

    #[test]
    fn vertical_bar_decoded() {
        // \x{2502} is U+2502 BOX DRAWINGS LIGHT VERTICAL (│)
        assert_eq!(decode_latin1_escapes(r"\x{2502}"), "│");
    }

    #[test]
    fn mixed_string_decoded() {
        let input = r"\x{2514}\x{2500} probe_demo\x{2500}0.1.0 (project app)";
        assert_eq!(
            decode_latin1_escapes(input),
            "└─ probe_demo─0.1.0 (project app)"
        );
    }

    #[test]
    fn plain_ascii_unchanged() {
        let input = "hello world";
        assert_eq!(decode_latin1_escapes(input), "hello world");
    }

    #[test]
    fn real_utf8_unchanged() {
        // Already real UTF-8 box drawing chars pass through as-is.
        let input = "└─ foo─1.0.0 (project app)";
        assert_eq!(decode_latin1_escapes(input), input);
    }

    #[test]
    fn malformed_no_closing_brace_passthrough() {
        // No closing brace: the escape is passed through verbatim.
        let input = r"\x{251C no closing brace";
        let out = decode_latin1_escapes(input);
        assert!(out.contains(r"\x{") || out.contains("251C"));
    }

    #[test]
    fn malformed_non_hex_passthrough() {
        // Non-hex digits inside braces: passthrough verbatim.
        let input = r"\x{ZZZZ}";
        let out = decode_latin1_escapes(input);
        assert!(out.contains(r"\x{ZZZZ}") || out.contains("ZZZZ"));
    }
}
