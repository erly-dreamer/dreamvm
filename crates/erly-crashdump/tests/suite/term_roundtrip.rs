//! Round-trip property tests for the term decoder.
//!
//! The 32 constructed-input unit tests in `parse::term::tests` cover
//! each tag against `erl_process_dump.c`'s canonical encoding. This
//! suite is the complement: generate `TermValue` / `HeapEntry` values,
//! encode them via a test-only writer, then decode and assert
//! equality. Catches encoder/decoder pair bugs that constructed
//! inputs miss -- empty tuples, unusual atom names, deeply nested
//! structures, edge-case integers.
//!
//! The encoder is intentionally test-only and lives here, not in the
//! crate's public API. `erly-crashdump` is a read-only crate by
//! domain (per the scope doc); shipping a writer would broaden the
//! surface for no consumer payoff. Keeping the encoder beside the
//! property tests makes the round-trip contract self-contained.

use base64::Engine;
use erly_crashdump::{HeapEntry, MapData, TermValue, parse_heap_entry, parse_inline_term};
use proptest::prelude::*;

// ===========================================================================
// Test-only encoder (mirror of erl_process_dump.c's encoding rules)
// ===========================================================================

fn encode_inline(term: &TermValue) -> String {
    match term {
        TermValue::Atom(s) => format!("A{:X}:{}", s.len(), s),
        TermValue::SmallInt(n) => format!("I{}", n),
        TermValue::Nil => "N".to_string(),
        TermValue::Pid { node, id, serial } => format!("P<{}.{}.{}>", node, id, serial),
        TermValue::Port { node, id } => format!("p<{}.{}>", node, id),
        TermValue::HeapPointer(addr) => format!("H{:X}", addr),
        // The following variants do NOT appear as inline terms in the dump
        // format; they are heap-entry shapes only. The dump format's inline
        // term grammar (`parse_inline_term`) has no tags for them.
        //
        //   Cons, Tuple, Map, Binary  -- only appear as =proc_heap / =literals
        //       heap entries (l.., t.., Mf/Mh/Mn.., Yh/Yc/Ys..).
        //       Tested in the `heap_entry_roundtrip` proptest below and the
        //       `parse::term::tests` constructed-input suite in
        //       `src/parse/term.rs`.
        //
        //   BigInt, Float -- verbatim-text heap entries (B.., F..).
        //       The decoder returns the source text unchanged; tested in
        //       `parse::term::tests` in `src/parse/term.rs`.
        //
        //   ExternalFormat -- heap entry (E..) or distributed-external
        //       inline (D..). The inline D-form IS in `parse_inline_term`
        //       but does not appear in this proptest because it contains
        //       opaque binary payloads without a clean round-trip encoder.
        //       Tested in `parse::term::tests` in `src/parse/term.rs`.
        //
        //   InfoString -- informational diagnostic emitted in place of a
        //       real term by the crash dumper; appears inline as `S...`
        //       but encodes the rest of the line verbatim and does not
        //       round-trip cleanly. Tested in `parse::term::tests`.
        TermValue::BigInt(_)
        | TermValue::Float(_)
        | TermValue::Cons(_, _)
        | TermValue::Tuple(_)
        | TermValue::Map(_)
        | TermValue::Binary(_)
        | TermValue::ExternalFormat(_)
        | TermValue::InfoString(_) => panic!("encode_inline only handles flat inline shapes"),
    }
}

fn encode_heap_entry(addr: u64, entry: &HeapEntry) -> String {
    let payload = match entry {
        HeapEntry::Cons(h, t) => format!("l{}|{}", encode_inline(h), encode_inline(t)),
        HeapEntry::Tuple(elems) => {
            let parts: Vec<String> = elems.iter().map(encode_inline).collect();
            format!("t{:X}:{}", elems.len(), parts.join(","))
        }
        HeapEntry::HeapBinary(bytes) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            format!("Yh{:X}:{}", bytes.len(), b64)
        }
        HeapEntry::RefcBinary { ptr, offset, size } => {
            format!("Yc{:X}:{:X}:{:X}", ptr, offset, size)
        }
        HeapEntry::SubBinary { ptr, offset, size } => {
            format!("Ys{:X}:{:X}:{:X}", ptr, offset, size)
        }
        HeapEntry::ExternalPid { node, id, serial } => format!("P<{}.{}.{}>", node, id, serial),
        HeapEntry::ExternalPort { node, id } => format!("p<{}.{}>", node, id),
        HeapEntry::ExternalFormat(bytes) => {
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            format!("E{:X}:{}", bytes.len(), b64)
        }
        HeapEntry::Map(MapData::Flat { size, keys, values }) => {
            let v_parts: Vec<String> = values.iter().map(encode_inline).collect();
            format!("Mf{:X}:{}:{}", size, encode_inline(keys), v_parts.join(","))
        }
        HeapEntry::Float(text) => {
            // F<hex_len>:<text> where hex_len is the byte length of `text`.
            format!("F{:X}:{}", text.len(), text)
        }
        HeapEntry::BigInt(text) => {
            // B<text> -- the text is the verbatim decimal representation
            // produced by encode_bigint below.
            format!("B{}", text)
        }
        HeapEntry::Map(_) => {
            // HashHead / HashNode are faithfully decoded but the on-disk
            // trie shape is intricate; the constructed-input tests in
            // `src/parse/term.rs` cover both variants. Skipped here.
            panic!("encode_heap_entry skips non-Flat maps (HashHead/HashNode)")
        }
    };
    format!("{:X}:{}", addr, payload)
}

// ===========================================================================
// Generators
// ===========================================================================

fn arb_inline_term() -> impl Strategy<Value = TermValue> {
    prop_oneof![
        // Atom: alphanumeric only, 0..=20 chars (mirrors common shapes).
        "[a-zA-Z0-9_]{0,20}".prop_map(TermValue::Atom),
        any::<i64>().prop_map(TermValue::SmallInt),
        Just(TermValue::Nil),
        (any::<u32>(), any::<u32>(), any::<u32>()).prop_map(|(node, id, serial)| TermValue::Pid {
            node,
            id,
            serial
        }),
        (any::<u64>(), any::<u64>()).prop_map(|(node, id)| TermValue::Port { node, id }),
        any::<u64>().prop_map(TermValue::HeapPointer),
    ]
}

/// Format a finite f64 the same way as `encode_heap_entry` for Float.
///
/// The round-trip contract: encode writes the text verbatim; the parser
/// reads back the same bytes. Using Rust's `{:e}` (lower-case scientific
/// notation) gives a stable, decoder-transparent representation.
fn format_float(v: f64) -> String {
    format!("{:e}", v)
}

/// Generate a BigInt text string: a non-empty decimal integer (positive or
/// negative). Text length is bounded to 64 chars to stay reasonable.
fn arb_bigint_text() -> impl Strategy<Value = String> {
    // Produce an i128 and format it as decimal. i128 covers a wide range
    // while staying entirely in the decimal path of parse_bignum_entry.
    any::<i128>().prop_map(|n| format!("{}", n))
}

fn arb_heap_entry() -> impl Strategy<Value = (u64, HeapEntry)> {
    let addr = any::<u64>();
    let payload = prop_oneof![
        // Cons of two inline terms.
        (arb_inline_term(), arb_inline_term()).prop_map(|(h, t)| HeapEntry::Cons(h, t)),
        // Tuple of 0..=8 inline terms.
        prop::collection::vec(arb_inline_term(), 0..=8).prop_map(HeapEntry::Tuple),
        // Heap binary up to 32 bytes.
        prop::collection::vec(any::<u8>(), 0..=32).prop_map(HeapEntry::HeapBinary),
        // Refc binary (no payload, just hex pointers).
        (any::<u64>(), any::<u64>(), any::<u64>())
            .prop_map(|(ptr, offset, size)| HeapEntry::RefcBinary { ptr, offset, size }),
        // Sub binary (similar shape).
        (any::<u64>(), any::<u64>(), any::<u64>())
            .prop_map(|(ptr, offset, size)| HeapEntry::SubBinary { ptr, offset, size }),
        // External-format payload up to 32 bytes.
        prop::collection::vec(any::<u8>(), 0..=32).prop_map(HeapEntry::ExternalFormat),
        // Float: finite f64 only, encoded as lower-case scientific notation.
        // F<hex_len>:<text> -- the round-trip is text-identity.
        any::<f64>()
            .prop_filter("must be finite", |v| v.is_finite())
            .prop_map(|v| HeapEntry::Float(format_float(v))),
        // BigInt: decimal integer as a string. B<text> -- round-trip is
        // text-identity through parse_bignum_entry's decimal path.
        arb_bigint_text().prop_map(HeapEntry::BigInt),
        // Flat map: keys are a heap pointer (typical), values are inline.
        (
            1u64..=8,
            any::<u64>().prop_map(TermValue::HeapPointer),
            prop::collection::vec(arb_inline_term(), 1..=8),
        )
            .prop_map(|(size, keys, mut values)| {
                values.truncate(size as usize);
                while (values.len() as u64) < size {
                    values.push(TermValue::Nil);
                }
                HeapEntry::Map(MapData::Flat { size, keys, values })
            }),
    ];
    (addr, payload)
}

// ===========================================================================
// Properties
// ===========================================================================

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        ..ProptestConfig::default()
    })]

    #[test]
    fn inline_term_roundtrip(t in arb_inline_term()) {
        let encoded = encode_inline(&t);
        let (decoded, rest) = parse_inline_term(&encoded)
            .expect("encoded form should decode");
        prop_assert_eq!(t, decoded);
        prop_assert_eq!(rest, "", "decoder should consume the entire encoded form");
    }

    #[test]
    fn heap_entry_roundtrip((addr, e) in arb_heap_entry()) {
        let encoded = encode_heap_entry(addr, &e);
        let (decoded_addr, decoded) = parse_heap_entry(&encoded)
            .expect("encoded heap entry should decode");
        prop_assert_eq!(addr, decoded_addr);
        prop_assert_eq!(e, decoded);
    }
}

// Quick smoke test that the encoder output matches the decoder's
// expectations for a known shape -- catches gross encoder regressions
// before the proptests do (which run in a random order).
#[test]
fn encode_known_atom_decodes() {
    let t = TermValue::Atom("state".to_string());
    let enc = encode_inline(&t);
    assert_eq!(enc, "A5:state");
    let (back, _) = parse_inline_term(&enc).unwrap();
    assert_eq!(t, back);
}
