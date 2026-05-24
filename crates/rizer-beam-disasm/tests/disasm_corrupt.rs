//! Corrupt-input tests for rizer-beam-disasm.
//!
//! The format-crate trust model says malformed or truncated `Code`
//! bytes surface as typed [`DisasmError`] variants, never a panic and
//! never a fabricated operand. Each test patches the committed smoke
//! fixture's `Code` chunk to inject one specific fault and asserts the
//! *specific* variant.
//!
//! The fixture is patched at the IFF level (locate the `Code` chunk,
//! splice new payload bytes, fix the chunk size + form size + pad) so
//! the result is a structurally-valid BEAM whose only fault is the one
//! under test.
//!
//! Binary literals are grouped to mirror the BEAM bit layout (tag in
//! the low 3 bits, size flags in bits 3-4), which reads against
//! `beam_disasm.erl` better than uniform 4-bit groups; the
//! byte-grouping lint is suppressed for that.
#![allow(clippy::unusual_byte_groupings)]

use rizer_beam_disasm::{DisasmError, disassemble};
use rizer_beam_format::ParsedBeam;

const SMOKE: &[u8] = include_bytes!("fixtures/disasm_smoke.beam");

/// Locate the `Code` chunk in an IFF BEAM: returns
/// `(header_offset, payload_offset, payload_len)`. The header offset
/// points at the 4-byte id; payload starts 8 bytes later.
fn find_code_chunk(bytes: &[u8]) -> (usize, usize, usize) {
    // Skip FOR1 / size / BEAM (12 bytes), then walk chunks.
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if id == b"Code" {
            return (pos, pos + 8, size);
        }
        let pad = (4 - size % 4) % 4;
        pos += 8 + size + pad;
    }
    panic!("Code chunk not found in fixture");
}

/// Rebuild a BEAM with the `Code` chunk payload replaced by
/// `new_payload`. Fixes the chunk size word, the IFF form size, and
/// the 4-byte pad so [`ParsedBeam::parse`] accepts the result.
fn with_code_payload(new_payload: &[u8]) -> Vec<u8> {
    let (hdr, payload_start, old_len) = find_code_chunk(SMOKE);
    let old_pad = (4 - old_len % 4) % 4;
    let new_pad = (4 - new_payload.len() % 4) % 4;

    let mut out = Vec::new();
    // Everything up to and including the chunk id (4 bytes after hdr).
    out.extend_from_slice(&SMOKE[..hdr + 4]);
    // New size word.
    out.extend_from_slice(&(new_payload.len() as u32).to_be_bytes());
    // New payload + pad.
    out.extend_from_slice(new_payload);
    out.extend(std::iter::repeat_n(0u8, new_pad));
    // The rest of the file, after the old payload + old pad.
    let rest_start = payload_start + old_len + old_pad;
    out.extend_from_slice(&SMOKE[rest_start..]);

    // Fix the IFF form size (offset 4, big-endian): total bytes after
    // the FOR1+size pair, i.e. out.len() - 8.
    let form_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&form_size.to_be_bytes());
    out
}

/// A minimal valid 20-byte `Code` sub-header (SubSize 16, InstrSet 0,
/// OpcodeMax 0, NumLabels 0, NumFunctions 0), then `stream`.
fn code_with_stream(stream: &[u8]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.extend_from_slice(&16u32.to_be_bytes()); // SubSize
    payload.extend_from_slice(&0u32.to_be_bytes()); // InstructionSet
    payload.extend_from_slice(&0u32.to_be_bytes()); // OpcodeMax
    payload.extend_from_slice(&0u32.to_be_bytes()); // NumLabels
    payload.extend_from_slice(&0u32.to_be_bytes()); // NumFunctions
    payload.extend_from_slice(stream);
    payload
}

fn disasm_patched(payload: &[u8]) -> Result<(), DisasmError> {
    let bytes = with_code_payload(payload);
    let beam = ParsedBeam::parse(&bytes).expect("patched fixture should still parse as IFF");
    disassemble(&beam).map(|_| ())
}

// --- Compact-term operand encoders (4-bit form) --------------------------
// Tag numbering: u=0, i=1, a=2, x=3, y=4, f=5, h=6, z=7.

/// A 4-bit tagged operand byte: NNNN:0:TTT.
fn tagged(tag: u8, val: u8) -> u8 {
    (val << 4) | tag
}

/// An 11-bit `u` operand (two bytes) for values up to 2047.
fn u11(val: u16) -> [u8; 2] {
    let b0 = (((val >> 8) as u8) << 5) | 0b0_1000; // NNN:01:000
    [b0, (val & 0xFF) as u8]
}

/// A `func_info/3` instruction: opcode 2, then module atom (index 1),
/// function atom (index 1), arity `u` 0. Atom index 1 resolves to the
/// fixture's module name, so function chunking accepts it.
fn func_info() -> Vec<u8> {
    vec![2, tagged(2, 1), tagged(2, 1), tagged(0, 0)]
}

/// A `label/1` instruction: opcode 1, then `u` value 1.
fn label1() -> Vec<u8> {
    vec![1, tagged(0, 1)]
}

#[test]
fn instruction_set_not_zero_is_typed_error() {
    let mut payload = code_with_stream(&[]);
    // InstructionSet word is at payload offset 4..8.
    payload[4..8].copy_from_slice(&1u32.to_be_bytes());
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::UnsupportedInstructionSet { found: 1 })
    ));
}

#[test]
fn code_header_shorter_than_20_bytes_is_typed_error() {
    // A 12-byte payload cannot hold the 20-byte sub-header.
    let payload = vec![0u8; 12];
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::CodeHeaderTruncated { len: 12 })
    ));
}

#[test]
fn opcode_zero_is_typed_error() {
    // Opcode byte 0 is not a valid opcode.
    let payload = code_with_stream(&[0x00]);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::UnknownOpcode { num: 0, .. })
    ));
}

#[test]
fn opcode_above_table_is_typed_error() {
    // Opcode 200 is past the 1-184 supported range (and past 191).
    let payload = code_with_stream(&[200]);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::UnknownOpcode { num: 200, .. })
    ));
}

#[test]
fn arity_overrun_past_end_of_stream_is_typed_error() {
    // Opcode 64 = move/2 needs two operands; supply only one byte then
    // run out mid-second-operand.
    let payload = code_with_stream(&[64, 0x10]); // move, one u operand, then EOF
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::Truncated { .. })
    ));
}

#[test]
fn truncated_mid_operand_is_typed_error() {
    // label/1 (opcode 1) with an 11-bit operand whose second byte is
    // missing.
    let b0 = ((0b011u8) << 5) | 0b0_1000; // 11-bit form, tag u
    let payload = code_with_stream(&[1, b0]);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::Truncated { .. })
    ));
}

#[test]
fn string_offset_past_strt_is_typed_error() {
    // bs_put_string/2 (opcode 92): operands [Len, Off]. Wrap it in a
    // minimal func_info/label so chunking succeeds, then give a Len/Off
    // slice past the (tiny) StrT chunk.
    //
    // Build: func_info {atom 1, atom 1, 0}, label 1, bs_put_string Len Off.
    let mut stream = func_info();
    stream.extend(label1());
    // bs_put_string/2 = opcode 92. Len = 100, Off = 100; both 11-bit.
    stream.push(92);
    stream.extend(u11(100)); // Len
    stream.extend(u11(100)); // Off
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::StringRangeOutOfRange { .. })
    ));
}

#[test]
fn literal_index_past_litt_is_typed_error() {
    // A move/2 (opcode 64) whose source operand is a z=4 literal with an
    // index past the fixture's LitT (the fixture has no LitT, so any
    // index is out of range). Wrap in func_info/label for chunking.
    let mut stream = func_info();
    stream.extend(label1());
    // move/2 = opcode 64: src = z=4 literal index 0, dst = x0.
    stream.push(64);
    stream.push(0b0100_0_111); // z, sub=4 literal
    stream.push(tagged(0, 0)); // nested u index 0
    stream.push(tagged(3, 0)); // x, value 0 (dst)
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::LiteralIndexOutOfRange { index: 0 })
    ));
}

#[test]
fn non_leading_instruction_before_first_func_info_is_typed_error() {
    // Only module-level label/line instructions may precede the first
    // func_info. A stray return (opcode 19, arity 0) before it is a
    // malformed stream; the decoder fails loud rather than sweeping it
    // into the first function's body.
    let mut stream = vec![19u8]; // return/0, before any func_info
    stream.extend(func_info());
    stream.extend(label1());
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::MalformedFunctionStructure {
            what: "non-label/line instruction before the first func_info"
        })
    ));
}

#[test]
fn lambda_index_past_funt_is_typed_error() {
    // make_fun3/3 (opcode 171): [Fun(idx), Dst, EnvList]. Index 0 with
    // no FunT chunk in the fixture is out of range.
    let mut stream = func_info();
    stream.extend(label1());
    // make_fun3/3 = opcode 171: Fun = u 0, Dst = x0, Env = z=1 empty list.
    stream.push(171);
    stream.push(tagged(0, 0)); // u, value 0 (lambda index)
    stream.push(tagged(3, 0)); // x, value 0 (dst)
    stream.push(0b0001_0_111); // z, sub=1 list
    stream.push(tagged(0, 0)); // nested u count 0 (empty list)
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::LambdaIndexOutOfRange { index: 0 })
    ));
}

/// Encode a nested-u value that exceeds u32::MAX (0x1_0000_0000 = 2^32).
///
/// The compact-int multi-byte form for 5 value bytes (n=3, byte_len=5):
///   b0 = (3 << 5) | 0b1_1000 = 0x78 (u-tag=0, bit3=1, bit4=1, n=3 in high 3 bits)
///   followed by 5 big-endian value bytes.
fn nested_u_over_u32_max() -> Vec<u8> {
    // Encode 0x1_0000_0000 (u32::MAX + 1) as a 5-byte BEAM compact-int (u-tag).
    // b0 layout: NNN:1:1:TTT where NNN=3 (n+2=5 bytes), tag=0 (u).
    // 0b011_1_1_000 = 0x78.
    vec![0x78, 0x01, 0x00, 0x00, 0x00, 0x00]
}

#[test]
fn float_reg_index_over_u32_max_is_typed_error() {
    // fmove/2 (opcode 96): src=z=2 fp-register with index 2^32, dst=x0.
    // A corrupted BEAM with a float-register index exceeding u32::MAX must
    // surface as IntegerTooWide, not silently truncate.
    let mut stream = func_info();
    stream.extend(label1());
    stream.push(96); // fmove/2
    stream.push(0b0010_0_111); // z, sub=2 (fp-register)
    stream.extend(nested_u_over_u32_max()); // nested-u: 2^32
    stream.push(tagged(3, 0)); // x, value 0 (dst)
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::IntegerTooWide { .. })
    ));
}

#[test]
fn typed_reg_type_index_over_u32_max_is_typed_error() {
    // move/2 (opcode 64): src=z=5 typed-reg (x0 with type-index 2^32), dst=x0.
    // A corrupted BEAM with a type annotation index exceeding u32::MAX must
    // surface as IntegerTooWide, not silently truncate.
    let mut stream = func_info();
    stream.extend(label1());
    stream.push(64); // move/2
    stream.push(0b0101_0_111); // z, sub=5 (typed-reg)
    stream.push(tagged(3, 0)); // nested register: x0
    stream.extend(nested_u_over_u32_max()); // nested-u type-index: 2^32
    stream.push(tagged(3, 0)); // x, value 0 (dst)
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::IntegerTooWide { .. })
    ));
}
