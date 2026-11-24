// Probe tests for erly-ei-term (ADR 0018 weak-probe convention).
//
// `probe` returns true when bytes look like an ei_format term starter
// after skipping leading whitespace. It is deliberately weak: a true
// result does not guarantee a successful parse. Consumers run it last,
// after all binary-format probes.

use erly_etf::ei::ei_term::probe;

#[test]
fn probe_accepts_term_starters() {
    for s in [
        "foo",        // bare atom
        "'quoted'",   // quoted atom
        "42",         // integer
        "-1",         // signed integer
        "+7",         // signed integer
        "3.14",       // float
        "[1,2]",      // list
        "{a,b}",      // tuple
        "\"string\"", // string
        "#{a => 1}",  // map
        "  [1]",      // leading whitespace then a starter
    ] {
        assert!(probe(s.as_bytes()), "probe should accept {s:?}");
    }
}

#[test]
fn probe_rejects_non_starters() {
    for s in [
        "",      // empty
        "   ",   // all whitespace
        "Var",   // uppercase (variable)
        "_X",    // underscore (variable)
        "<<1>>", // binary (no << case)
        "~a",    // vararg format directive
        "#x",    // # not followed by {
        "$a",    // char literal (not the dialect)
        "@foo",  // punctuation start
        ".5",    // bare dot
        "-foo",  // sign not followed by digit
    ] {
        assert!(!probe(s.as_bytes()), "probe should reject {s:?}");
    }
}

#[test]
fn probe_does_not_panic_on_binary_format_bytes() {
    // A weak probe must never panic on arbitrary bytes, including the
    // leading bytes of binary formats consumers probe before this one.
    let samples: &[&[u8]] = &[
        &[0x83, 0x68, 0x02],       // ETF version + small tuple header
        &[0x46, 0x4f, 0x52, 0x31], // "FOR1" (BEAM IFF)
        &[0x00, 0x00, 0x00, 0x00], // zeros
        &[0xff, 0xfe, 0xfd],       // high bytes
        &[],                       // empty
        "héllo".as_bytes(),        // utf-8 multibyte lead (0xc3)
    ];
    for s in samples {
        let _ = probe(s); // must not panic
    }
}
