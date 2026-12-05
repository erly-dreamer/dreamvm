// Real-fixture atom table tests for erly_symbols::Atom.
//
// Fixture provenance:
//   tests/fixtures/test_simple.beam
//     Source: test_simple.erl (fixture originally sourced from a sibling
//     Rust/BEAM analyser). The committed bytes' compile_info records
//     compiler version 9.0.4.
//     Atom table extracted 2026-05-07 via:
//       erl -noshell -eval '{ok,{_,[{atoms,A}]}}=beam_lib:chunks("test_simple.beam",[atoms]),
//                           [io:format("~p ~s~n",[I,atom_to_list(N)])||{I,N}<-A],init:stop().'
//
//   tests/fixtures/cross_lang_calls_gleam.beam
//     Source: cross_lang_calls_gleam.beam (fixture originally sourced from a sibling Rust/BEAM analyser)
//     Erlang module that calls a Gleam module; the atom table therefore
//     contains both Erlang-style and Gleam-style (no '@' here, but Gleam
//     module refs would be present in a cross-lang cluster).
//     Atom table extracted 2026-05-07 via same command.
//
// The test reads the AtU8 chunk from the committed bytes, interns every
// atom via Atom::from_utf8, and verifies the expected names and count.
// This keeps erly-symbols at layer 0 (no BEAM parser dep) while still
// testing against real on-disk bytes.

use erly_symbols::{Atom, AtomError};

// ---- expected atom tables (1-based, index 0 is the sentinel empty entry)

const TEST_SIMPLE_ATOMS: &[&str] = &[
    "test_simple",
    "hello",
    "world",
    "add",
    "erlang",
    "+",
    "module_info",
    "get_module_info",
];

const CROSS_LANG_ATOMS: &[&str] = &[
    "cross_lang_calls_gleam",
    "ok_call",
    "example",
    "add",
    "wrong_call",
    "foo",
    "module_info",
    "erlang",
    "get_module_info",
];

// ---- tiny inline IFF / AtU8 reader (no dep on erly-beam) ----------

/// Read the AtU8 chunk payload from a BEAM IFF form, returning each
/// atom name as a String.
///
/// The IFF layout:
///   "FOR1" <size:32be> "BEAM" [chunks...]
/// Each chunk:
///   <id:4 bytes> <size:32be> <data:size bytes> <padding to 4 bytes>
///
/// AtU8 payload:
///   <count:32be/signed> <entries...>
///
/// When count >= 0 (legacy OTP):
///   Each entry: <len:8> <bytes:len>
///
/// When count < 0 (modern OTP 28+, |count| atoms):
///   Each entry length uses BEAM's variable-length encoding
///   (`decode_arg_val/1` in lib/stdlib/src/beam_lib.erl). This reader
///   implements that encoding's single- and two-byte forms only and
///   rejects longer tag forms; see `decode_arg_val` below for the
///   bit-level layout it accepts.
fn read_atu8_atoms(beam_bytes: &[u8]) -> Vec<String> {
    // Sanity-check the IFF header.
    assert!(beam_bytes.len() >= 12);
    assert_eq!(&beam_bytes[0..4], b"FOR1");
    assert_eq!(&beam_bytes[8..12], b"BEAM");

    let declared_form_size = u32::from_be_bytes(beam_bytes[4..8].try_into().unwrap()) as usize;
    let form_end = 8 + declared_form_size;
    assert!(form_end <= beam_bytes.len());

    let mut pos = 12usize;
    while pos + 8 <= form_end {
        let id = &beam_bytes[pos..pos + 4];
        let size = u32::from_be_bytes(beam_bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let data_start = pos + 8;
        let data_end = data_start + size;
        assert!(data_end <= form_end, "chunk data exceeds form boundary");
        let data = &beam_bytes[data_start..data_end];

        if id == b"AtU8" {
            return parse_atu8_payload(data);
        }

        let padded = (size + 3) & !3usize;
        pos = data_start + padded;
    }
    panic!("no AtU8 chunk found in BEAM file");
}

fn parse_atu8_payload(data: &[u8]) -> Vec<String> {
    assert!(data.len() >= 4, "AtU8 payload too short");
    let raw = u32::from_be_bytes(data[0..4].try_into().unwrap());
    let signed = raw as i32;
    let (count, long_form) = if signed < 0 {
        ((-signed) as usize, true)
    } else {
        (signed as usize, false)
    };

    let mut atoms = Vec::with_capacity(count);
    let mut pos = 4usize;
    for _ in 0..count {
        let (len, new_pos) = if long_form {
            decode_arg_val(data, pos)
        } else {
            assert!(
                pos < data.len(),
                "AtU8 payload truncated at atom length byte"
            );
            (data[pos] as usize, pos + 1)
        };
        pos = new_pos;
        let name_bytes = &data[pos..pos + len];
        pos += len;
        atoms.push(String::from_utf8(name_bytes.to_vec()).expect("AtU8 names must be valid UTF-8"));
    }
    atoms
}

/// Decode the BEAM variable-length atom-name length used in the modern
/// AtU8 long-form (OTP 28+). Returns (length_value, next_pos).
///
/// The encoding (from decode_arg_val/1 in lib/stdlib/src/beam_lib.erl):
///   1-byte form: b & 0x08 == 0  -> len = (b >> 4) & 0x0F
///   2-byte form: b & 0x10 == 0  -> len = ((b >> 5) << 8) | next_byte
/// Name-length values past the byte forms are not capped here; the
/// 255-scalar atom limit is [`Atom::from_utf8`]'s contract.
fn decode_arg_val(data: &[u8], pos: usize) -> (usize, usize) {
    let b = data[pos];
    if b & 0x08 == 0 {
        // 1-byte form: length in the top nibble.
        let len = ((b >> 4) & 0x0F) as usize;
        (len, pos + 1)
    } else if b & 0x10 == 0 {
        // 2-byte form: 3 bits from b plus a full next byte.
        let next = data[pos + 1] as usize;
        let len = (((b >> 5) as usize) << 8) | next;
        (len, pos + 2)
    } else {
        panic!("unsupported variable-length tag byte {b:#04x} at offset {pos}");
    }
}

/// Build a minimal BEAM IFF form whose AtU8 chunk holds one atom in the
/// modern negative-count long form, with the name length encoded in the
/// two-byte variable-length form.
fn one_atom_long_form_beam(name: &str) -> Vec<u8> {
    let name_bytes = name.as_bytes();
    // Two-byte length form: tag bits 0b01000 in b, with bits 5..8
    // carrying the length's high byte.
    let tag = (((name_bytes.len() >> 8) as u8) << 5) | 0x08;
    let mut payload = Vec::with_capacity(4 + 2 + name_bytes.len());
    payload.extend_from_slice(&(-1_i32).to_be_bytes());
    payload.push(tag);
    payload.push((name_bytes.len() & 0xFF) as u8);
    payload.extend_from_slice(name_bytes);

    let mut form = Vec::with_capacity(4 + 8 + payload.len() + 3);
    form.extend_from_slice(b"BEAM");
    form.extend_from_slice(b"AtU8");
    form.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    form.extend_from_slice(&payload);
    while form.len() % 4 != 0 {
        form.push(0);
    }

    let mut bytes = Vec::with_capacity(8 + form.len());
    bytes.extend_from_slice(b"FOR1");
    bytes.extend_from_slice(&(form.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&form);
    bytes
}

// ---- tests ----

#[test]
fn test_simple_all_atoms_intern() {
    let bytes = include_bytes!("../fixtures/test_simple.beam");
    let names = read_atu8_atoms(bytes);

    assert_eq!(
        names.len(),
        TEST_SIMPLE_ATOMS.len(),
        "expected {} atoms, got {}",
        TEST_SIMPLE_ATOMS.len(),
        names.len()
    );
    for (parsed, expected) in names.iter().zip(TEST_SIMPLE_ATOMS) {
        assert_eq!(parsed.as_str(), *expected);
        // Every name must intern via from_utf8 and round-trip through as_bytes.
        let atom = Atom::from_utf8(parsed.as_bytes())
            .unwrap_or_else(|e| panic!("atom {:?} failed to intern: {e}", parsed));
        assert_eq!(atom.as_bytes(), parsed.as_bytes());
    }
}

#[test]
fn cross_lang_all_atoms_intern() {
    let bytes = include_bytes!("../fixtures/cross_lang_calls_gleam.beam");
    let names = read_atu8_atoms(bytes);

    assert_eq!(
        names.len(),
        CROSS_LANG_ATOMS.len(),
        "expected {} atoms, got {}",
        CROSS_LANG_ATOMS.len(),
        names.len()
    );
    for (parsed, expected) in names.iter().zip(CROSS_LANG_ATOMS) {
        assert_eq!(parsed.as_str(), *expected);
        let atom = Atom::from_utf8(parsed.as_bytes())
            .unwrap_or_else(|e| panic!("atom {:?} failed to intern: {e}", parsed));
        assert_eq!(atom.as_bytes(), parsed.as_bytes());
    }
}

#[test]
fn long_form_two_byte_length_decodes_a_256_byte_name() {
    // OTP 29.1.2 emits AtU8 names of 128 two-byte scalars (256 UTF-8
    // bytes) through the two-byte variable-length length form. The
    // reader must decode it, and 128 scalars is under Atom's 255-scalar
    // cap, so interning succeeds.
    let name = "é".repeat(128);
    assert_eq!(name.len(), 256);
    assert_eq!(name.chars().count(), 128);

    let names = read_atu8_atoms(&one_atom_long_form_beam(&name));
    assert_eq!(names, vec![name.clone()]);
    let atom = Atom::from_utf8(names[0].as_bytes()).expect("128 scalars is a legal atom");
    assert_eq!(atom.as_str(), name);
}

#[test]
fn long_form_name_over_the_atom_cap_is_rejected_by_from_utf8() {
    // The reader carries the name verbatim; the 255-scalar atom cap is
    // Atom::from_utf8's contract, not the chunk reader's.
    let name = "x".repeat(300);

    let names = read_atu8_atoms(&one_atom_long_form_beam(&name));
    assert_eq!(names, vec![name.clone()]);
    assert!(matches!(
        Atom::from_utf8(name.as_bytes()),
        Err(AtomError::TooLong)
    ));
}
