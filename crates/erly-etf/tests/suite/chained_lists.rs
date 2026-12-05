// A chain of LIST_EXT segments is the one list it spells.
//
// ETF lets a list be written in segments: `LIST_EXT n e1..en Tail`, where
// Tail may itself be a `LIST_EXT` (or a `STRING_EXT`). OTP itself writes
// one `LIST_EXT` per list, but a peer may write each cons cell as its own
// segment. The decoder must return the same `Term` for both forms, so a
// decoded `Term::List` is never empty and its tail is never a `Term::List`.
//
// The two differential replies are chain-encoded wire bytes captured from
// a BEAM peer node's replies (one `LIST_EXT` segment per cons cell, as a
// non-OTP writer may produce); the oracle entries give the pinned OTP's
// flat bytes for the same values.

use erly_etf::{
    DecodeError, Term, decode_term_resolving_cache_refs, decode_with_prefix, encode_with_prefix,
};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn hex_bytes(hex: &str) -> Vec<u8> {
    assert!(
        hex.len().is_multiple_of(2),
        "hex string has odd length: {hex:?}"
    );
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("valid hex"))
        .collect()
}

fn with_prefix(mut v: Vec<u8>) -> Vec<u8> {
    let mut out = vec![131];
    out.append(&mut v);
    out
}

const ORACLE_TOML: &str = include_str!("../fixtures/etf_oracle.toml");

/// OTP's flat bytes for the entry whose description matches, as produced
/// against the pinned OTP (see the fixture header).
fn oracle_bytes(description: &str) -> Vec<u8> {
    #[derive(serde::Deserialize)]
    struct Oracle {
        #[serde(default)]
        entry: Vec<OracleEntry>,
    }
    #[derive(serde::Deserialize)]
    struct OracleEntry {
        description: String,
        encoded_hex: String,
    }
    let oracle: Oracle = toml::from_str(ORACLE_TOML).expect("valid etf_oracle.toml");
    let mut matches = oracle
        .entry
        .iter()
        .filter(|entry| entry.description == description);
    let Some(entry) = matches.next() else {
        panic!("no oracle entry described {description:?}");
    };
    assert!(
        matches.next().is_none(),
        "duplicate oracle entries described {description:?}"
    );
    hex_bytes(&entry.encoded_hex)
}

/// A BEAM peer's `process_info/2` reply as captured on the wire:
/// every outer cons cell stands in its own `LIST_EXT` segment, and the
/// stack trace is a one-cell chain inside an element.
const CHAINED_PROCESS_INFO_HEX: &str = "836c000000016802770f726567697374657265645f6e616d65770f736f636b65745f72656769737472796c0000000168027706737461747573770777616974696e676c00000001680277116d6573736167655f71756575655f6c656e61006c00000001680277066d656d6f727962000007486c000000016802770a726564756374696f6e7361086c000000016802770c696e697469616c5f63616c6c6803770f736f636b65745f72656769737472797705737461727461006c0000000168026802770a64696374696f6e617279770d24696e697469616c5f63616c6c7709756e646566696e65646c000000016802771263757272656e745f737461636b74726163656c000000016804770f736f636b65745f726567697374727977046c6f6f7061016a6a6a";

/// A BEAM peer's `code:is_loaded/1` reply as captured on the wire: a
/// chain of one-byte cells whose last tail is a `STRING_EXT` of one byte.
const CHAINED_STRING_TAIL_HEX: &str = "836802770466696c656c0000000161726c0000000161696c00000001617a6c0000000161656c0000000161726c00000001612d6c0000000161746c0000000161726c0000000161616c0000000161636c0000000161656c00000001612d6c0000000161636c0000000161616c00000001616c6c00000001616c6c0000000161736c00000001612d6c0000000161686c0000000161656c00000001616c6c0000000161706c0000000161656c0000000161726c00000001612e6c0000000161626c0000000161656c0000000161616b00016d";

// ---------------------------------------------------------------------------
// The captured replies read as the flat forms OTP writes
// ---------------------------------------------------------------------------

#[test]
fn a_chained_process_info_reply_reads_as_the_flat_otp_form() {
    let chained = hex_bytes(CHAINED_PROCESS_INFO_HEX);
    let flat = oracle_bytes("process_info reply fields of a socket_registry process");

    let chained_term = decode_with_prefix(&chained).unwrap();
    let flat_term = decode_with_prefix(&flat).unwrap();
    assert_eq!(chained_term, flat_term);
    assert_eq!(encode_with_prefix(&chained_term), flat);
}

#[test]
fn a_chain_that_ends_in_a_string_ext_tail_is_one_proper_charlist() {
    let chained = hex_bytes(CHAINED_STRING_TAIL_HEX);
    let flat = oracle_bytes("tuple naming a beam file by its string name");

    let chained_term = decode_with_prefix(&chained).unwrap();
    let flat_term = decode_with_prefix(&flat).unwrap();
    assert_eq!(chained_term, flat_term);
    // The charlist is one list: every byte is an element, the tail is Nil,
    // and re-encoding writes one STRING_EXT for the whole charlist.
    let Term::Tuple(fields) = &chained_term else {
        panic!("expected a tuple, got {chained_term:?}");
    };
    let Term::List { elements, tail } = &fields[1] else {
        panic!("expected a charlist, got {:?}", fields[1]);
    };
    assert_eq!(elements.len(), 29);
    assert!(matches!(**tail, Term::Nil));
    assert_eq!(encode_with_prefix(&chained_term), flat);
}

#[test]
fn a_one_cell_chain_ending_in_nil_is_already_the_flat_form() {
    // Control: a chain of one cell ending in NIL is byte-identical to the
    // flat form, so it read right before segments continued lists.
    let bytes = hex_bytes("836c00000001680277066c6567616379770764656661756c746a");
    let term = decode_with_prefix(&bytes).unwrap();
    assert_eq!(
        term,
        Term::List {
            elements: vec![Term::Tuple(vec![
                Term::Atom(Atom::known("legacy")),
                Term::Atom(Atom::known("default")),
            ])],
            tail: Box::new(Term::Nil),
        }
    );
    assert_eq!(encode_with_prefix(&term), bytes);
}

// ---------------------------------------------------------------------------
// Segment edges, hand-built bytes
// ---------------------------------------------------------------------------

#[test]
fn a_chain_with_a_non_list_tail_is_one_improper_list() {
    // LIST_EXT 1 a (LIST_EXT 1 b c) is [a, b | c], not a list nested in a tail.
    let bytes = with_prefix(vec![
        108, 0, 0, 0, 1, // LIST_EXT len=1
        97, 1, // element a
        108, 0, 0, 0, 1, // tail: another LIST_EXT len=1
        97, 2, // element b
        97, 3, // non-list tail c
    ]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::List {
            elements: vec![Term::SmallInteger(1), Term::SmallInteger(2)],
            tail: Box::new(Term::SmallInteger(3)),
        }
    );
}

#[test]
fn a_list_in_element_position_is_an_element_not_a_tail() {
    // LIST_EXT 1 (LIST_EXT 1 x NIL) NIL is [[x]].
    let bytes = with_prefix(vec![
        108, 0, 0, 0, 1, // LIST_EXT len=1
        108, 0, 0, 0, 1, // element position: its own list
        97, 9, 106, // inner tail Nil
        106, // outer tail Nil
    ]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::List {
            elements: vec![Term::List {
                elements: vec![Term::SmallInteger(9)],
                tail: Box::new(Term::Nil),
            }],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn a_zero_length_segment_is_its_tail() {
    // Erlang has no empty cons, so a segment of length 0 is its tail term.
    assert_eq!(
        decode_with_prefix(&with_prefix(vec![108, 0, 0, 0, 0, 106])).unwrap(),
        Term::Nil
    );
    assert_eq!(
        decode_with_prefix(&with_prefix(vec![108, 0, 0, 0, 0, 97, 7])).unwrap(),
        Term::SmallInteger(7)
    );

    // In tail position a zero-length segment adds nothing.
    let proper = with_prefix(vec![
        108, 0, 0, 0, 1, 97, 1, // [a]
        108, 0, 0, 0, 0, 106, // zero-length segment, tail Nil
    ]);
    assert_eq!(
        decode_with_prefix(&proper).unwrap(),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::Nil),
        }
    );
    let improper = with_prefix(vec![
        108, 0, 0, 0, 1, 97, 1, // [a]
        108, 0, 0, 0, 0, 97, 2, // zero-length segment whose tail is b
    ]);
    assert_eq!(
        decode_with_prefix(&improper).unwrap(),
        Term::List {
            elements: vec![Term::SmallInteger(1)],
            tail: Box::new(Term::SmallInteger(2)),
        }
    );
}

#[test]
fn mixed_segment_lengths_join_in_order() {
    // LIST_EXT 2 a b (LIST_EXT 1 c NIL) is [a, b, c].
    let bytes = with_prefix(vec![
        108, 0, 0, 0, 2, // LIST_EXT len=2
        97, 1, 97, 2, // elements a b
        108, 0, 0, 0, 1, // tail segment len=1
        97, 3,   // element c
        106, // tail Nil
    ]);
    assert_eq!(
        decode_with_prefix(&bytes).unwrap(),
        Term::List {
            elements: vec![
                Term::SmallInteger(1),
                Term::SmallInteger(2),
                Term::SmallInteger(3),
            ],
            tail: Box::new(Term::Nil),
        }
    );
}

#[test]
fn a_chained_proper_list_re_encodes_to_the_flat_form() {
    // [a, b] written as two chained segments re-encodes the way OTP writes it.
    let a = &[119, 1, b'a']; // SMALL_ATOM_UTF8_EXT "a"
    let b = &[119, 1, b'b'];
    let mut chained = with_prefix(vec![108, 0, 0, 0, 1]);
    chained.extend_from_slice(a); // segment with a
    let mut chained_tail = vec![108, 0, 0, 0, 1];
    chained_tail.extend_from_slice(b); // segment with b
    chained_tail.push(106); // tail Nil
    chained.extend_from_slice(&chained_tail);

    let term = decode_with_prefix(&chained).unwrap();
    let mut flat = with_prefix(vec![108, 0, 0, 0, 2]);
    flat.extend_from_slice(a);
    flat.extend_from_slice(b);
    flat.push(106);
    assert_eq!(encode_with_prefix(&term), flat);
}

#[test]
fn a_million_one_cell_segments_decode_within_a_smoke_deadline() {
    // A chain of one-element segments must decode without re-copying the
    // elements decoded so far: a splice that appends each finished tail's
    // elements into its parent is quadratic and cannot finish this input
    // within the budget. One size plus one wall-clock bound is a smoke
    // witness for that design, not a scaling measurement.
    const CELLS: usize = 1_000_000;
    let mut bytes = Vec::with_capacity(CELLS * 7 + 2);
    bytes.push(131);
    for _ in 0..CELLS {
        bytes.extend_from_slice(&[108, 0, 0, 0, 1, 97, 1]);
    }
    bytes.push(106);

    let start = std::time::Instant::now();
    let term = decode_with_prefix(&bytes).unwrap();
    let elapsed = start.elapsed();
    let Term::List { elements, tail } = &term else {
        panic!("expected a flat list, got {term:?}");
    };
    assert_eq!(elements.len(), CELLS);
    assert!(matches!(**tail, Term::Nil));
    assert!(
        elapsed.as_secs() < 30,
        "million-segment chain must decode within the smoke deadline, took {elapsed:?}"
    );
}

#[test]
fn truncation_and_lying_lengths_keep_their_errors() {
    // A chain cut before its tail is truncated.
    let cut = with_prefix(vec![108, 0, 0, 0, 1, 97, 1]);
    assert_eq!(
        decode_with_prefix(&cut).unwrap_err(),
        DecodeError::Truncated
    );

    // A tail-position segment that declares 2^32-1 elements with no bytes
    // behind it is truncated, not an allocation.
    let lying = with_prefix(vec![108, 0, 0, 0, 1, 97, 1, 108, 255, 255, 255, 255]);
    assert_eq!(
        decode_with_prefix(&lying).unwrap_err(),
        DecodeError::Truncated
    );

    // The same lying length continued with one element still runs out.
    let lying_continued = with_prefix(vec![108, 0, 0, 0, 1, 97, 1, 108, 255, 255, 255, 255, 97, 1]);
    assert_eq!(
        decode_with_prefix(&lying_continued).unwrap_err(),
        DecodeError::Truncated
    );
}

#[test]
fn an_atom_cache_ref_inside_a_chain_resolves() {
    let attab = [Atom::known("a"), Atom::known("b")];
    let bytes = [
        108, 0, 0, 0, 1, // LIST_EXT len=1
        82, 0, // element: cache ref a
        108, 0, 0, 0, 1, // tail segment
        82, 1,   // element: cache ref b
        106, // tail Nil
    ];
    assert_eq!(
        decode_term_resolving_cache_refs(&bytes, &attab).unwrap(),
        (
            Term::List {
                elements: vec![Term::Atom(Atom::known("a")), Term::Atom(Atom::known("b")),],
                tail: Box::new(Term::Nil),
            },
            &[][..],
        )
    );
    assert_eq!(
        decode_term_resolving_cache_refs(&bytes, &[]).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 0 }
    );
    // With the first reference resolved but the second absent, decoding
    // fails at the later boundary instead.
    let first_only = [Atom::known("a")];
    assert_eq!(
        decode_term_resolving_cache_refs(&bytes, &first_only).unwrap_err(),
        DecodeError::InvalidAtomCacheRef { tix: 1 }
    );
}
