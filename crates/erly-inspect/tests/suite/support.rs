//! Helpers shared by the frozen-ETF oracle modules in this test suite.

/// Decode a lowercase hex string (the `reply_hex` fixture form) into the
/// bytes `decode_with_prefix` expects. `scenario` names the fixture entry
/// being decoded so a malformed `reply_hex` identifies its scenario instead
/// of failing with a bare shape complaint.
pub(crate) fn hex_decode(scenario: &str, s: &str) -> Vec<u8> {
    assert!(
        s.len().is_multiple_of(2) && s.bytes().all(|b| b.is_ascii_hexdigit()),
        "{scenario}: fixture hex must be even-length ASCII hex, got {s:?}"
    );
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).expect("valid hex byte"))
        .collect()
}
