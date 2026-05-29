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
//! - `Rf<hex_bytes>` -- fun reference (external-format hex bytes)

use base64::Engine;

pub use crate::types::{HeapEntry, MapData, TermValue};

/// Pre-allocation cap for Vec::with_capacity on untrusted hex-parsed
/// counts (tuple arity, map size, atom-table size). Mirrors the
/// ATOM_COUNT_CAP discipline in atoms.rs: a corrupt entry that
/// declares an absurdly large arity triggers this bound rather than
/// an OOM. This is a correctness bound, not a security limit; the
/// actual parse still fails clean when input is exhausted.
const INLINE_COUNT_CAP: usize = 65536;

/// Parse one inline term from the start of `input`.
///
/// Returns `(term, remaining_input)` on success. Returns `None` when the
/// first character does not match an inline-term tag or the encoding is
/// malformed.
pub fn parse_inline_term(input: &str) -> Option<(TermValue, &str)> {
    if input.is_empty() {
        return None;
    }
    match input.as_bytes()[0] {
        b'A' => parse_atom_term(input),
        b'I' => parse_small_int_term(input),
        b'N' => Some((TermValue::Nil, &input[1..])),
        b'P' => parse_pid_term(input),
        b'p' => parse_port_term(input),
        b'S' => parse_info_string_term(input),
        b'H' => parse_heap_pointer_term(input),
        b'D' => parse_distributed_external_term(input),
        _ => None,
    }
}

/// Parse one heap-entry line: `<hex_addr>:<payload>`.
///
/// Returns `(address, entry)` on success. Returns `None` for empty input,
/// malformed addresses, or unknown payload tags.
pub fn parse_heap_entry(input: &str) -> Option<(u64, HeapEntry)> {
    let colon_pos = input.find(':')?;
    let addr = u64::from_str_radix(&input[..colon_pos], 16).ok()?;
    let payload = &input[colon_pos + 1..];
    let entry = parse_heap_entry_payload(payload)?;
    Some((addr, entry))
}

fn parse_heap_entry_payload(payload: &str) -> Option<HeapEntry> {
    if payload.is_empty() {
        return None;
    }
    let bytes = payload.as_bytes();
    match bytes[0] {
        b'l' => parse_cons_entry(payload),
        b't' => parse_tuple_entry(payload),
        b'F' => parse_float_entry(payload),
        b'B' => parse_bignum_entry(payload),
        b'P' => parse_external_pid_entry(payload),
        b'p' => parse_external_port_entry(payload),
        b'E' => parse_external_format_entry(payload),
        b'Y' if payload.len() > 1 => match bytes[1] {
            b'h' => parse_heap_binary_entry(payload),
            b'c' => parse_refc_binary_entry(payload),
            b's' => parse_sub_binary_entry(payload),
            _ => None,
        },
        b'M' if payload.len() > 1 => match bytes[1] {
            b'f' => parse_flatmap_entry(payload),
            b'h' => parse_hashmap_head_entry(payload),
            b'n' => parse_hashmap_node_entry(payload),
            _ => None,
        },
        b'R' if payload.len() > 1 && bytes[1] == b'f' => parse_fun_ref_entry(payload),
        _ => None,
    }
}

fn parse_inline_terms_separated(mut remaining: &str, count: usize) -> Option<Vec<TermValue>> {
    let mut terms = Vec::with_capacity(count.min(INLINE_COUNT_CAP));
    for i in 0..count {
        if i > 0 && remaining.starts_with(',') {
            remaining = &remaining[1..];
        }
        let (term, rest) = parse_inline_term(remaining)?;
        terms.push(term);
        remaining = rest;
    }
    Some(terms)
}

fn parse_atom_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let colon = rest.find(':')?;
    let byte_count = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    if after_colon.len() < byte_count {
        return None;
    }
    let atom_str = &after_colon[..byte_count];
    Some((
        TermValue::Atom(atom_str.to_string()),
        &after_colon[byte_count..],
    ))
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

fn parse_info_string_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let trimmed = rest.trim_end();
    Some((TermValue::InfoString(trimmed.to_string()), ""))
}

fn parse_distributed_external_term(input: &str) -> Option<(TermValue, &str)> {
    let rest = &input[1..];
    let colon1 = rest.find(':')?;
    let attab_size = usize::from_str_radix(&rest[..colon1], 16).ok()?;
    let mut remaining = &rest[colon1 + 1..];

    for _ in 0..attab_size {
        let (_, rest) = parse_atom_term(remaining)?;
        remaining = rest;
    }

    remaining = remaining.strip_prefix('E')?;

    let colon2 = remaining.find(':')?;
    let data_size = usize::from_str_radix(&remaining[..colon2], 16).ok()?;
    let after_colon2 = &remaining[colon2 + 1..];
    let b64_len = b64_encoded_len(data_size);
    if after_colon2.len() < b64_len {
        return None;
    }
    let b64_data = &after_colon2[..b64_len];
    let data = base64::engine::general_purpose::STANDARD
        .decode(b64_data)
        .ok()?;
    Some((TermValue::ExternalFormat(data), &after_colon2[b64_len..]))
}

fn parse_cons_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let (head, rest) = parse_inline_term(rest)?;
    let rest = rest.strip_prefix('|')?;
    let (tail, _) = parse_inline_term(rest)?;
    Some(HeapEntry::Cons(head, tail))
}

fn parse_tuple_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let colon = rest.find(':')?;
    let arity = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let remaining = &rest[colon + 1..];
    let elements = parse_inline_terms_separated(remaining, arity)?;
    Some(HeapEntry::Tuple(elements))
}

fn parse_float_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let colon = rest.find(':')?;
    let len = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    if after_colon.len() < len {
        return None;
    }
    Some(HeapEntry::Float(after_colon[..len].to_string()))
}

fn parse_bignum_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let s = if let Some(hex) = rest.strip_prefix("-16#") {
        let end = hex
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(hex.len());
        if end == 0 {
            return None;
        }
        format!("-16#{}", &hex[..end])
    } else if let Some(hex) = rest.strip_prefix("16#") {
        let end = hex
            .find(|c: char| !c.is_ascii_hexdigit())
            .unwrap_or(hex.len());
        if end == 0 {
            return None;
        }
        format!("16#{}", &hex[..end])
    } else {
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
        rest[..i].to_string()
    };
    Some(HeapEntry::BigInt(s))
}

fn parse_external_pid_entry(payload: &str) -> Option<HeapEntry> {
    let rest = payload[1..].strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    let mut parts = inner.splitn(3, '.');
    let node: u32 = parts.next()?.parse().ok()?;
    let id: u32 = parts.next()?.parse().ok()?;
    let serial: u32 = parts.next()?.parse().ok()?;
    Some(HeapEntry::ExternalPid { node, id, serial })
}

fn parse_external_port_entry(payload: &str) -> Option<HeapEntry> {
    let rest = payload[1..].strip_prefix('<')?;
    let end = rest.find('>')?;
    let inner = &rest[..end];
    let mut parts = inner.splitn(2, '.');
    let node: u64 = parts.next()?.parse().ok()?;
    let id: u64 = parts.next()?.parse().ok()?;
    Some(HeapEntry::ExternalPort { node, id })
}

fn parse_external_format_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[1..];
    let colon = rest.find(':')?;
    let size = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    let b64_len = b64_encoded_len(size);
    if after_colon.len() < b64_len {
        return None;
    }
    let b64_data = &after_colon[..b64_len];
    let data = base64::engine::general_purpose::STANDARD
        .decode(b64_data)
        .ok()?;
    Some(HeapEntry::ExternalFormat(data))
}

fn parse_heap_binary_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon = rest.find(':')?;
    let size = usize::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    let b64_len = b64_encoded_len(size);
    if after_colon.len() < b64_len {
        return None;
    }
    let b64_data = &after_colon[..b64_len];
    let data = base64::engine::general_purpose::STANDARD
        .decode(b64_data)
        .ok()?;
    Some(HeapEntry::HeapBinary(data))
}

fn parse_refc_binary_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let mut parts = rest.splitn(3, ':');
    let ptr = u64::from_str_radix(parts.next()?, 16).ok()?;
    let offset = u64::from_str_radix(parts.next()?, 16).ok()?;
    let size_str = parts.next()?;
    let size_end = size_str
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(size_str.len());
    if size_end == 0 {
        return None;
    }
    let size = u64::from_str_radix(&size_str[..size_end], 16).ok()?;
    Some(HeapEntry::RefcBinary { ptr, offset, size })
}

fn parse_sub_binary_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let mut parts = rest.splitn(3, ':');
    let ptr = u64::from_str_radix(parts.next()?, 16).ok()?;
    let offset = u64::from_str_radix(parts.next()?, 16).ok()?;
    let size_str = parts.next()?;
    let size_end = size_str
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(size_str.len());
    if size_end == 0 {
        return None;
    }
    let size = u64::from_str_radix(&size_str[..size_end], 16).ok()?;
    Some(HeapEntry::SubBinary { ptr, offset, size })
}

fn parse_flatmap_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon = rest.find(':')?;
    let size = u64::from_str_radix(&rest[..colon], 16).ok()?;
    let after_colon = &rest[colon + 1..];
    let (keys, rest) = parse_inline_term(after_colon)?;
    let rest = rest.strip_prefix(':')?;
    let values = parse_inline_terms_separated(rest, size as usize)?;
    Some(HeapEntry::Map(MapData::Flat { size, keys, values }))
}

fn parse_hashmap_head_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon1 = rest.find(':')?;
    let size = u64::from_str_radix(&rest[..colon1], 16).ok()?;
    let after_colon1 = &rest[colon1 + 1..];
    let colon2 = after_colon1.find(':')?;
    let node_arity = u64::from_str_radix(&after_colon1[..colon2], 16).ok()?;
    let remaining = &after_colon1[colon2 + 1..];
    let elements = parse_inline_terms_separated(remaining, node_arity as usize)?;
    Some(HeapEntry::Map(MapData::HashHead {
        size,
        node_arity,
        elements,
    }))
}

fn parse_hashmap_node_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let colon = rest.find(':')?;
    let node_arity = u64::from_str_radix(&rest[..colon], 16).ok()?;
    let remaining = &rest[colon + 1..];
    let elements = parse_inline_terms_separated(remaining, node_arity as usize)?;
    Some(HeapEntry::Map(MapData::HashNode {
        node_arity,
        elements,
    }))
}

fn parse_fun_ref_entry(payload: &str) -> Option<HeapEntry> {
    let rest = &payload[2..];
    let end = rest
        .find(|c: char| !c.is_ascii_hexdigit())
        .unwrap_or(rest.len());
    if end == 0 {
        return None;
    }
    let data = hex_decode(&rest[..end])?;
    Some(HeapEntry::ExternalFormat(data))
}

fn b64_encoded_len(n: usize) -> usize {
    if n == 0 { 0 } else { n.div_ceil(3) * 4 }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    for chunk in bytes.chunks_exact(2) {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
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
    fn heap_fun_ref_decoded_as_external_format() {
        let (_, e) = parse_heap_entry("AAAA:Rf0102AABB").unwrap();
        assert_eq!(e, HeapEntry::ExternalFormat(vec![0x01, 0x02, 0xAA, 0xBB]));
    }

    #[test]
    fn heap_invalid_address() {
        assert!(parse_heap_entry("ZZZ:t0:").is_none());
    }

    #[test]
    fn heap_empty() {
        assert!(parse_heap_entry("").is_none());
    }

    #[test]
    fn b64_len_aligns_to_4() {
        assert_eq!(b64_encoded_len(0), 0);
        assert_eq!(b64_encoded_len(1), 4);
        assert_eq!(b64_encoded_len(3), 4);
        assert_eq!(b64_encoded_len(4), 8);
        assert_eq!(b64_encoded_len(5), 8);
    }

    #[test]
    fn hex_decode_bytes() {
        assert_eq!(hex_decode("01FF").unwrap(), vec![0x01, 0xFF]);
        assert_eq!(hex_decode("aabb").unwrap(), vec![0xAA, 0xBB]);
        assert!(hex_decode("0").is_none()); // odd length
        assert!(hex_decode("0G").is_none()); // bad nibble
    }

    // Allocation-cap tests: a corrupt arity/size field with an absurd
    // hex value (FFFFFFFF) must not trigger a ~40GB pre-allocation.
    // The parser returns None (input exhausted before declared arity)
    // -- passing without OOM is the assertion.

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
