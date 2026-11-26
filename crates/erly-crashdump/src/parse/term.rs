//! BEAM crash-dump term decoder.
//!
//! Parses the custom text-based term encoding used in OTP crash dumps for
//! heap contents, messages, process dictionaries, persistent terms, and
//! stack variables. This is **not** the standard ETF (`term_to_binary`)
//! format; it is a custom encoding produced by
//! `erts/emulator/beam/erl_process_dump.c` with single-character type tags.
//!
//! Tag table (from `erl_process_dump.c`):
//!
//! Inline tags (used in [`parse_inline_term`]):
//!
//! - `A<hex_len>:<utf8>` -- atom, len in hex bytes
//! - `I<decimal>` -- small integer
//! - `N` -- nil
//! - `P<a.b.c>` -- external pid
//! - `p<n.id>` -- external port
//! - `S<rest>` -- info string (consumes the rest of the line)
//! - `H<hex>` -- heap pointer
//! - `D<hex_attab>:E<hex_size>:<b64>` -- distributed external term
//!
//! Heap-entry tags (used in [`parse_heap_entry`] after the
//! `<hex_addr>:` prefix):
//!
//! - `l<head>|<tail>` -- cons cell
//! - `t<hex_arity>:<elem,...>` -- tuple
//! - `F<hex_len>:<text>` -- float
//! - `B<bignum>` -- bignum
//! - `Yh<hex_size>:<b64>` -- heap binary
//! - `Yc<hex_ptr>:<hex_offset>:<hex_size>` -- refc binary
//! - `Ys<hex_ptr>:<hex_offset>:<hex_size>` -- sub-binary
//! - `Mf<hex_size>:<keys>:<values>` -- flat map
//! - `Mh<hex_size>:<hex_arity>:<elements>` -- hashmap head
//! - `Mn<hex_arity>:<elements>` -- hashmap node
//! - `P<a.b.c>` -- external pid (same shape as inline)
//! - `p<n.id>` -- external port (same shape as inline)
//! - `E<hex_size>:<b64>` -- external-format payload

use super::binary::BinaryEncoding;

pub use crate::types::{HeapEntry, MapData, TermValue};

/// Parse one inline term from the start of `input`.
///
/// Returns `(term, remaining_input)` on success. Returns `None` when the
/// first character does not match an inline-term tag or the encoding is
/// malformed. Binary payloads use the 0.5 Base64 encoding.
/// For a distributed term, keep the input if you need the original atom
/// translation table. The value carries the declared first payload and the
/// remainder starts immediately after it.
pub fn parse_inline_term(input: &str) -> Option<(TermValue, &str)> {
    parse_inline_term_with(input, BinaryEncoding::Base64)
}

pub(crate) fn parse_inline_term_with(
    input: &str,
    encoding: BinaryEncoding,
) -> Option<(TermValue, &str)> {
    match *input.as_bytes().first()? {
        b'A' => parse_atom_term(input),
        b'I' => parse_small_int_term(input),
        b'N' => Some((TermValue::Nil, &input[1..])),
        b'P' => parse_pid_term(input),
        b'p' => parse_port_term(input),
        b'S' => parse_info_string_term(input),
        b'H' => parse_heap_pointer_term(input),
        b'D' => parse_distributed_external_term(input, encoding),
        _ => None,
    }
}

/// Parse one heap-entry line: `<hex_addr>:<payload>`.
///
/// Returns `(address, entry)` on success and `None` for malformed rows.
/// Binary payloads use the 0.5 Base64 encoding.
pub fn parse_heap_entry(input: &str) -> Option<(u64, HeapEntry)> {
    parse_heap_entry_with(input, BinaryEncoding::Base64)
}

pub(crate) fn parse_heap_entry_with(
    input: &str,
    encoding: BinaryEncoding,
) -> Option<(u64, HeapEntry)> {
    let (address, payload) = input.split_once(':')?;
    let addr = u64::from_str_radix(address, 16).ok()?;
    let entry = parse_heap_entry_payload(payload, encoding)?;
    Some((addr, entry))
}

fn parse_heap_entry_payload(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let bytes = payload.as_bytes();
    match *bytes.first()? {
        b'l' => parse_cons_entry(payload, encoding),
        b't' => parse_tuple_entry(payload, encoding),
        b'F' => parse_float_entry(payload),
        b'B' => parse_bignum_entry(payload),
        b'P' => parse_external_pid_entry(payload),
        b'p' => parse_external_port_entry(payload),
        b'E' => parse_binary_entry(&payload[1..], encoding, HeapEntry::ExternalFormat),
        b'Y' if payload.len() > 1 => match bytes[1] {
            b'h' => parse_binary_entry(&payload[2..], encoding, HeapEntry::HeapBinary),
            b'c' | b's' => parse_binary_reference(payload),
            _ => None,
        },
        b'M' if payload.len() > 1 => match bytes[1] {
            b'f' => parse_flatmap_entry(payload, encoding),
            b'h' => parse_hashmap_head_entry(payload, encoding),
            b'n' => parse_hashmap_node_entry(payload, encoding),
            _ => None,
        },
        _ => None,
    }
}

fn parse_inline_terms_separated(
    mut remaining: &str,
    count: usize,
    encoding: BinaryEncoding,
) -> Option<Vec<TermValue>> {
    // Reserve bound: a declared count larger than the bytes left on the
    // line cannot have a complete payload, so reject before building any
    // vector. The vector then grows only while terms actually parse.
    // Distributed-atom scanning (`parse_distributed_external_term`) walks
    // its own translation table and does not go through this reserve.
    if count > remaining.len() {
        return None;
    }
    let mut terms = Vec::new();
    for i in 0..count {
        // Observer accepts adjacent terms when a separator is missing.
        if i > 0 && remaining.starts_with(',') {
            remaining = &remaining[1..];
        }
        let (term, rest) = parse_inline_term_with(remaining, encoding)?;
        terms.push(term);
        remaining = rest;
    }
    remaining.trim_end().is_empty().then_some(terms)
}

fn parse_atom_term(input: &str) -> Option<(TermValue, &str)> {
    let (atom, rest) = parse_atom_text(input)?;
    Some((TermValue::Atom(atom.to_owned()), rest))
}

fn parse_atom_text(input: &str) -> Option<(&str, &str)> {
    let (len, text) = input.strip_prefix('A')?.split_once(':')?;
    text.split_at_checked(usize::from_str_radix(len, 16).ok()?)
}

fn parse_small_int_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let bytes = rest.as_bytes();
    let mut i = 0;
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
    }
    let digit_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == digit_start {
        return None;
    }
    let val: i64 = rest[..i].parse().ok()?;
    Some((TermValue::SmallInt(val), &rest[i..]))
}

fn parse_pid_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = input[1..].strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    let remaining = &rest[end + 1..];
    let mut parts = inner.splitn(3, '.');
    let node: u32 = parts.next()?.parse().ok()?;
    let id: u32 = parts.next()?.parse().ok()?;
    let serial: u32 = parts.next()?.parse().ok()?;
    Some((TermValue::Pid { node, id, serial }, remaining))
}

fn parse_port_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = input[1..].strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    let remaining = &rest[end + 1..];
    let mut parts = inner.splitn(2, '.');
    let node: u64 = parts.next()?.parse().ok()?;
    let id: u64 = parts.next()?.parse().ok()?;
    Some((TermValue::Port { node, id }, remaining))
}

fn parse_heap_pointer_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let end = rest
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let addr = u64::from_str_radix(&rest[..end], 16).ok()?;
    Some((TermValue::HeapPointer(addr), &rest[end..]))
}

/// Parse an information string (`S...`): the rest of the line.
///
/// Only the terminal blanks of the info-string grammar are stripped
/// -- space, carriage return, linefeed, and tab, matching Observer's
/// `skip_blanks` (`lib/observer/src/crashdump_viewer.erl`). Other
/// Unicode whitespace is content and is preserved.
fn parse_info_string_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let trimmed = rest.trim_end_matches([' ', '\r', '\n', '\t']);
    Some((TermValue::InfoString(trimmed.to_string()), ""))
}

fn parse_distributed_external_term(
    input: &str,
    encoding: BinaryEncoding,
) -> Option<(TermValue, &str)> {
    let (attab_size, mut remaining) = input[1..].split_once(':')?;
    let attab_size = usize::from_str_radix(attab_size, 16).ok()?;

    for _ in 0..attab_size {
        let (_, rest) = parse_atom_text(remaining)?;
        remaining = rest;
    }

    let (data, rest) = encoding.decode(remaining.strip_prefix('E')?)?;
    Some((TermValue::ExternalFormat(data), rest))
}

fn parse_cons_entry(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let (head, rest) = parse_inline_term_with(rest, encoding)?;
    let rest = rest.strip_prefix('|')?;
    let (tail, rest) = parse_inline_term_with(rest, encoding)?;
    rest.trim_end()
        .is_empty()
        .then_some(HeapEntry::Cons(head, tail))
}

fn parse_tuple_entry(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let colon = rest.find(':')?;
    let arity = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let remaining = &rest[colon + 1..];
    let elements = parse_inline_terms_separated(remaining, arity, encoding)?;
    Some(HeapEntry::Tuple(elements))
}

fn parse_float_entry(payload: &str) -> Option<HeapEntry> {
    let (len, text) = payload[1..].split_once(':')?;
    let len = usize::from_str_radix(len, 16).ok()?;
    let (float, rest) = text.split_at_checked(len)?;
    let (whole, fraction) = float.split_once('.')?;
    if whole.trim_start_matches(['-', '+']).is_empty()
        || !fraction.starts_with(|c: char| c.is_ascii_digit())
        || !float.parse::<f64>().ok()?.is_finite()
        || !rest.trim_end().is_empty()
    {
        return None;
    }
    Some(HeapEntry::Float(float.to_owned()))
}

fn parse_bignum_entry(payload: &str) -> Option<HeapEntry> {
    let spelling = payload[1..].trim_end();
    let unsigned = spelling.strip_prefix('-').unwrap_or(spelling);
    let valid = if let Some(hex) = unsigned.strip_prefix("16#") {
        !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        !unsigned.is_empty() && unsigned.bytes().all(|b| b.is_ascii_digit())
    };
    valid.then(|| HeapEntry::BigInt(spelling.to_owned()))
}

fn parse_external_pid_entry(payload: &str) -> Option<HeapEntry> {
    let (TermValue::Pid { node, id, serial }, rest) = parse_pid_term(payload)? else {
        return None;
    };
    rest.trim_end()
        .is_empty()
        .then_some(HeapEntry::ExternalPid { node, id, serial })
}

fn parse_external_port_entry(payload: &str) -> Option<HeapEntry> {
    let (TermValue::Port { node, id }, rest) = parse_port_term(payload)? else {
        return None;
    };
    rest.trim_end()
        .is_empty()
        .then_some(HeapEntry::ExternalPort { node, id })
}

fn parse_binary_entry(
    payload: &str,
    encoding: BinaryEncoding,
    entry: fn(Vec<u8>) -> HeapEntry,
) -> Option<HeapEntry> {
    let (data, rest) = encoding.decode(payload)?;
    rest.trim_end().is_empty().then(|| entry(data))
}

fn parse_binary_reference(payload: &str) -> Option<HeapEntry> {
    let mut parts = payload[2..].trim_end().splitn(3, ':');
    let ptr = u64::from_str_radix(parts.next()?, 16).ok()?;
    let offset = u64::from_str_radix(parts.next()?, 16).ok()?;
    let size = u64::from_str_radix(parts.next()?, 16).ok()?;
    Some(if payload.starts_with("Yc") {
        HeapEntry::RefcBinary { ptr, offset, size }
    } else {
        HeapEntry::SubBinary { ptr, offset, size }
    })
}

fn parse_flatmap_entry(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon = rest.find(':')?;
    let size = u64::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    let (keys, rest) = parse_inline_term_with(after_colon, encoding)?;
    let rest = rest.strip_prefix(':')?;
    let values = parse_inline_terms_separated(rest, usize::try_from(size).ok()?, encoding)?;
    Some(HeapEntry::Map(MapData::Flat { size, keys, values }))
}

fn parse_hashmap_head_entry(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon1 = rest.find(':')?;
    let size = u64::from_str_radix(&rest[..colon1], 16).ok()?;
    let after_colon1 = &rest[colon1 + 1..];
    let colon2 = after_colon1.find(':')?;
    let node_arity = u64::from_str_radix(&after_colon1[..colon2], 16).ok()?;
    let remaining = &after_colon1[colon2 + 1..];
    let elements =
        parse_inline_terms_separated(remaining, usize::try_from(node_arity).ok()?, encoding)?;
    Some(HeapEntry::Map(MapData::HashHead {
        size,
        node_arity,
        elements,
    }))
}

fn parse_hashmap_node_entry(payload: &str, encoding: BinaryEncoding) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon = rest.find(':')?;
    let node_arity = u64::from_str_radix(&rest[..colon], 16).ok()?;
    let remaining = &rest[colon + 1..];
    let elements =
        parse_inline_terms_separated(remaining, usize::try_from(node_arity).ok()?, encoding)?;
    Some(HeapEntry::Map(MapData::HashNode {
        node_arity,
        elements,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Inline-term parsers ----------------------------------------------------

    #[test]
    fn inline_atom() {
        let (t, rest) = parse_inline_term("A5:state").unwrap();
        assert_eq!(t, TermValue::Atom("state".to_string()));
        assert_eq!(rest, "");
    }

    #[test]
    fn inline_atom_with_trailing() {
        let (t, rest) = parse_inline_term("A3:foo,I1").unwrap();
        assert_eq!(t, TermValue::Atom("foo".to_string()));
        assert_eq!(rest, ",I1");
    }

    #[test]
    fn inline_small_int_positive() {
        let (t, rest) = parse_inline_term("I42").unwrap();
        assert_eq!(t, TermValue::SmallInt(42));
        assert_eq!(rest, "");
    }

    #[test]
    fn inline_small_int_negative() {
        let (t, _) = parse_inline_term("I-7").unwrap();
        assert_eq!(t, TermValue::SmallInt(-7));
    }

    #[test]
    fn inline_nil() {
        let (t, rest) = parse_inline_term("N").unwrap();
        assert_eq!(t, TermValue::Nil);
        assert_eq!(rest, "");
    }

    #[test]
    fn inline_pid() {
        let (t, _) = parse_inline_term("P<0.42.0>").unwrap();
        assert_eq!(
            t,
            TermValue::Pid {
                node: 0,
                id: 42,
                serial: 0
            }
        );
    }

    #[test]
    fn inline_port() {
        let (t, _) = parse_inline_term("p<0.5>").unwrap();
        assert_eq!(t, TermValue::Port { node: 0, id: 5 });
    }

    #[test]
    fn inline_heap_pointer() {
        let (t, rest) = parse_inline_term("H7F98C2A19038,N").unwrap();
        assert_eq!(t, TermValue::HeapPointer(0x7F98C2A19038));
        assert_eq!(rest, ",N");
    }

    #[test]
    fn inline_info_string_consumes_rest() {
        let (t, rest) = parse_inline_term("Sthe rest of this line").unwrap();
        assert_eq!(
            t,
            TermValue::InfoString("the rest of this line".to_string())
        );
        assert_eq!(rest, "");
    }

    #[test]
    fn inline_info_string_strips_only_the_grammar_blanks() {
        // Observer's `skip_blanks` strips terminal space, CR, LF, and
        // tab only. Other Unicode whitespace is content.
        let (t, _) = parse_inline_term("Sreturn addr (mod:fn/1) \r\n\t").unwrap();
        assert_eq!(
            t,
            TermValue::InfoString("return addr (mod:fn/1)".to_string())
        );
        let (t, _) = parse_inline_term("Strailing\u{00a0}").unwrap();
        assert_eq!(t, TermValue::InfoString("trailing\u{00a0}".to_string()));
        let (t, _) = parse_inline_term("Strailing \u{000b}").unwrap();
        assert_eq!(t, TermValue::InfoString("trailing \u{000b}".to_string()));
    }

    #[test]
    fn inline_unknown_returns_none() {
        assert!(parse_inline_term("Z").is_none());
        assert!(parse_inline_term("").is_none());
    }

    // Heap-entry parsers ----------------------------------------------------

    #[test]
    fn heap_cons() {
        let (addr, e) = parse_heap_entry("ABCD:lA3:foo|N").unwrap();
        assert_eq!(addr, 0xABCD);
        assert_eq!(
            e,
            HeapEntry::Cons(TermValue::Atom("foo".into()), TermValue::Nil)
        );
    }

    #[test]
    fn heap_tuple_arity_zero() {
        let (_, e) = parse_heap_entry("1:t0:").unwrap();
        assert_eq!(e, HeapEntry::Tuple(vec![]));
    }

    #[test]
    fn heap_tuple_with_pid_and_port() {
        let line = "7F98C2A2100C:t3:P<0.10.0>,p<0.5>,I0";
        let (_, e) = parse_heap_entry(line).unwrap();
        assert_eq!(
            e,
            HeapEntry::Tuple(vec![
                TermValue::Pid {
                    node: 0,
                    id: 10,
                    serial: 0,
                },
                TermValue::Port { node: 0, id: 5 },
                TermValue::SmallInt(0),
            ])
        );
    }

    #[test]
    fn heap_float() {
        let (_, e) = parse_heap_entry("ABCD:F5:1.5e2").unwrap();
        assert_eq!(e, HeapEntry::Float("1.5e2".to_string()));
    }

    #[test]
    fn heap_bignum_decimal() {
        let (_, e) = parse_heap_entry("ABCD:B12345678901234567890").unwrap();
        assert_eq!(e, HeapEntry::BigInt("12345678901234567890".to_string()));
    }

    #[test]
    fn heap_bignum_negative_hex() {
        let (_, e) = parse_heap_entry("ABCD:B-16#FFAA").unwrap();
        assert_eq!(e, HeapEntry::BigInt("-16#FFAA".to_string()));
    }

    #[test]
    fn heap_external_pid() {
        let (_, e) = parse_heap_entry("7F98C2A21004:P<0.42.0>").unwrap();
        assert_eq!(
            e,
            HeapEntry::ExternalPid {
                node: 0,
                id: 42,
                serial: 0,
            }
        );
    }

    #[test]
    fn heap_refc_binary() {
        let (_, e) = parse_heap_entry("AAAA:Yc55EAA4C901C0:0:44").unwrap();
        assert_eq!(
            e,
            HeapEntry::RefcBinary {
                ptr: 0x55EAA4C901C0,
                offset: 0,
                size: 0x44,
            }
        );
    }

    #[test]
    fn heap_sub_binary() {
        let (_, e) = parse_heap_entry("AAAA:Ys55EAA4C901C0:0:A").unwrap();
        assert_eq!(
            e,
            HeapEntry::SubBinary {
                ptr: 0x55EAA4C901C0,
                offset: 0,
                size: 0xA,
            }
        );
    }

    #[test]
    fn heap_zero_byte_binary() {
        let (_, e) = parse_heap_entry("AAAA:Yh0:").unwrap();
        assert_eq!(e, HeapEntry::HeapBinary(vec![]));
    }

    #[test]
    fn heap_flatmap() {
        let line = "AAAA:Mf2:H7F98C2A8EC88:H7F98C2A8ECA0,H7F98C2A8ECB8";
        let (_, e) = parse_heap_entry(line).unwrap();
        match e {
            HeapEntry::Map(MapData::Flat { size, keys, values }) => {
                assert_eq!(size, 2);
                assert_eq!(keys, TermValue::HeapPointer(0x7F98C2A8EC88));
                assert_eq!(values.len(), 2);
            }
            other => panic!("expected FlatMap, got {:?}", other),
        }
    }

    #[test]
    fn heap_hashmap_head() {
        let line = "AAAA:Mh4:2:A3:key,I1";
        let (_, e) = parse_heap_entry(line).unwrap();
        match e {
            HeapEntry::Map(MapData::HashHead {
                size,
                node_arity,
                elements,
            }) => {
                assert_eq!(size, 4);
                assert_eq!(node_arity, 2);
                assert_eq!(elements.len(), 2);
            }
            other => panic!("expected HashHead, got {:?}", other),
        }
    }

    #[test]
    fn heap_hashmap_node() {
        let line = "AAAA:Mn2:A3:foo,I99";
        let (_, e) = parse_heap_entry(line).unwrap();
        match e {
            HeapEntry::Map(MapData::HashNode {
                node_arity,
                elements,
            }) => {
                assert_eq!(node_arity, 2);
                assert_eq!(elements.len(), 2);
            }
            other => panic!("expected HashNode, got {:?}", other),
        }
    }

    #[test]
    fn heap_invalid_address() {
        assert!(parse_heap_entry("ZZZ:t0:").is_none());
    }

    #[test]
    fn heap_empty() {
        assert!(parse_heap_entry("").is_none());
    }

    // Short-body rejection checks: each shape declares more child terms
    // than the line has bytes for, so the shared separator parser returns
    // None before building any vector. The assertions only prove that the
    // four shapes reject cleanly (`is_none`) without an allocation
    // failure; they do not pin the parser's internal reserve policy.

    #[test]
    fn tuple_absurd_arity_returns_none_not_oom() {
        // tFFFFFFFF: declares 2^32-1 elements; real payload has none.
        let result = parse_heap_entry("AAAA:tFFFFFFFF:");
        assert!(
            result.is_none(),
            "absurd arity tuple must fail clean, got {:?}",
            result
        );
    }

    #[test]
    fn flatmap_absurd_size_returns_none_not_oom() {
        // MfFFFFFFFF: declares ~4 billion values; real payload has none.
        let result = parse_heap_entry("AAAA:MfFFFFFFFF:N:");
        assert!(
            result.is_none(),
            "absurd size flatmap must fail clean, got {:?}",
            result
        );
    }

    #[test]
    fn hashmap_head_absurd_arity_returns_none_not_oom() {
        // MhFFFF:FFFFFFFF: large size, absurd node_arity.
        let result = parse_heap_entry("AAAA:MhFFFF:FFFFFFFF:");
        assert!(
            result.is_none(),
            "absurd arity hashmap head must fail clean, got {:?}",
            result
        );
    }

    #[test]
    fn hashmap_node_absurd_arity_returns_none_not_oom() {
        // MnFFFFFFFF: declares ~4 billion elements; real payload has none.
        let result = parse_heap_entry("AAAA:MnFFFFFFFF:");
        assert!(
            result.is_none(),
            "absurd arity hashmap node must fail clean, got {:?}",
            result
        );
    }
}
