//! Corrupt-input tests for erly-beam.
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

use erly_beam::ParsedBeam;
use erly_beam::disasm::{DisasmError, disassemble};

const SMOKE: &[u8] = include_bytes!("../fixtures/disasm_smoke.beam");
const CORPUS_CORE: &[u8] = include_bytes!("../fixtures/disasm_corpus_core.beam");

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

/// Locate any named chunk in an IFF BEAM: returns
/// `(header_offset, payload_offset, payload_len)`. Panics if the
/// chunk is absent, because the test is asserting on a known fixture.
fn find_named_chunk(bytes: &[u8], name: &[u8; 4]) -> (usize, usize, usize) {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if id == name.as_ref() {
            return (pos, pos + 8, size);
        }
        let pad = (4 - size % 4) % 4;
        pos += 8 + size + pad;
    }
    panic!("chunk {:?} not found in fixture", std::str::from_utf8(name));
}

/// Rebuild a BEAM from `base` with the named chunk's payload replaced
/// by `new_payload`. Fixes the chunk size word and the IFF form size.
fn with_named_chunk_payload(base: &[u8], name: &[u8; 4], new_payload: &[u8]) -> Vec<u8> {
    let (hdr, payload_start, old_len) = find_named_chunk(base, name);
    let old_pad = (4 - old_len % 4) % 4;
    let new_pad = (4 - new_payload.len() % 4) % 4;

    let mut out = Vec::new();
    out.extend_from_slice(&base[..hdr + 4]);
    out.extend_from_slice(&(new_payload.len() as u32).to_be_bytes());
    out.extend_from_slice(new_payload);
    out.extend(std::iter::repeat_n(0u8, new_pad));
    let rest_start = payload_start + old_len + old_pad;
    out.extend_from_slice(&base[rest_start..]);

    let form_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&form_size.to_be_bytes());
    out
}

fn disasm_bytes(bytes: &[u8]) -> Result<(), DisasmError> {
    let beam = ParsedBeam::parse(bytes).expect("fixture should parse as IFF");
    disassemble(&beam).map(|_| ())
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
    // Opcode 200 is past the supported OTP 29 range.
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

/// A top-level `u` whose nine-byte magnitude exceeds `u64`.
///
/// Wide `u` values are valid in value positions such as `bs_match` bit
/// sizes. In a lambda-index position the resolve pass must reject one:
/// every `FunT` ordinal originates as `u32`.
fn u_over_u64() -> Vec<u8> {
    let mut encoded = vec![0b111_11_000, tagged(0, 0)];
    encoded.extend_from_slice(&[0xFF; 9]);
    encoded
}

#[test]
fn make_fun2_lambda_index_over_u64_is_typed_error() {
    let mut stream = func_info();
    stream.extend(label1());
    stream.push(103); // make_fun2/1
    stream.extend(u_over_u64());
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::LambdaIndexTooWide { magnitude_bytes: 9 })
    ));
}

#[test]
fn make_fun3_lambda_index_over_u64_is_typed_error() {
    let mut stream = func_info();
    stream.extend(label1());
    stream.push(171); // make_fun3/3
    stream.extend(u_over_u64());
    stream.push(tagged(3, 0)); // x0 destination
    stream.push(0b0001_0_111); // z=1 list
    stream.push(tagged(0, 0)); // empty environment
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::LambdaIndexTooWide { magnitude_bytes: 9 })
    ));
}

#[test]
fn call_fun2_integer_lambda_index_over_u64_is_typed_error() {
    let mut stream = func_info();
    stream.extend(label1());
    stream.push(178); // call_fun2/3
    stream.extend(u_over_u64());
    stream.push(tagged(0, 0)); // arity 0
    stream.push(tagged(3, 0)); // function in x0
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::LambdaIndexTooWide { magnitude_bytes: 9 })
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

// --- ImportIndexOutOfRange ------------------------------------------------
//
// resolve_inst (beam_disasm.erl:880) resolves call_ext's second operand
// as a 0-based ImpT index via `lookup(MFAix+1, Imports)`. The smoke
// fixture has 3 imports (lists:reverse/1, erlang:get_module_info/1,
// erlang:get_module_info/2), so any MFAix >= 3 is out of range.
//
// Verified: removing the `index < table.len()` guard in resolve.rs
// makes this test fail with an index-out-of-bounds panic instead of
// the typed error.

#[test]
fn call_ext_import_index_out_of_range_is_typed_error() {
    // call_ext/2 (opcode 7): [N, MFAix]. Wrap in func_info + label so
    // function chunking succeeds, then emit call_ext with N=u(1) and
    // MFAix=u11(99). The smoke fixture's ImpT has 3 entries, so index
    // 99 triggers ImportIndexOutOfRange from resolve.rs:191.
    let mut stream = func_info();
    stream.extend(label1());
    // call_ext/2 = opcode 7: N = u 1, MFAix = u11 99 (out of range).
    stream.push(7);
    stream.push(tagged(0, 1)); // u, value 1 (N = arity)
    stream.extend(u11(99)); // u11, value 99 (import index)
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::ImportIndexOutOfRange { index: 99 })
    ));
}

// --- MalformedFunT --------------------------------------------------------
//
// decode_funt (resolve.rs:37-79) validates the FunT layout in two
// places:
//   (a) chunk shorter than 4-byte count word (resolve.rs:42-45)
//   (b) body length != Count * 24 bytes (resolve.rs:51-54)
// The corpus_core fixture has a FunT chunk (one 24-byte entry, count=1).
// Both tests patch that chunk to break the layout.
//
// Verified: removing the respective length guards in resolve.rs makes
// each test fall through to an index panic or wrong-size decode
// instead of the typed error.

#[test]
fn funt_shorter_than_count_word_is_typed_error() {
    // A FunT payload of 3 bytes cannot hold the 4-byte count word.
    // Patching the corpus_core FunT to 3 bytes triggers the first guard
    // in decode_funt (resolve.rs:42-45).
    let bytes = with_named_chunk_payload(CORPUS_CORE, b"FunT", &[0u8, 0, 0]);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedFunT {
            what: "chunk shorter than the 4-byte count word"
        })
    ));
}

#[test]
fn funt_body_length_not_multiple_of_24_is_typed_error() {
    // FunT with a body that is not a multiple of the 24-byte entry
    // stride (a partial trailing row): decode_funt rejects it.
    // Payload layout: 4-byte count word (=1) + 23 body bytes.
    let mut payload = Vec::new();
    payload.extend_from_slice(&1u32.to_be_bytes()); // Count = 1
    payload.extend(std::iter::repeat_n(0u8, 23)); // 23 != 1*24
    let bytes = with_named_chunk_payload(CORPUS_CORE, b"FunT", &payload);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedFunT {
            what: "body length is not a multiple of the 24-byte entry stride"
        })
    ));
}

// --- ChunkDecode ----------------------------------------------------------
//
// disassemble decodes four sibling chunks via erly-beam and
// wraps failures as ChunkDecode:
//   - LitT: beam.literals() returns Err
//   - ImpT: beam.imports() returns Err
//   - Line: beam.lines() returns Err
//   - CInf: beam.compile_info() returns Err
// Patching the respective chunk to a single 0x00 byte gives a byte
// slice that the format decoder cannot parse, surfacing ChunkDecode.
//
// Verified: each error path is exercised by its specific chunk being
// corrupt; a valid fixture passes all three decoders cleanly.

#[test]
fn corrupt_litt_chunk_surfaces_chunk_decode_error() {
    // A 1-byte LitT payload cannot be a valid compressed literal table;
    // erly-beam's literal decoder will return Err, which
    // disassemble wraps as ChunkDecode { table: "LitT", .. }.
    let bytes = with_named_chunk_payload(CORPUS_CORE, b"LitT", &[0x00]);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::ChunkDecode { table: "LitT", .. })
    ));
}

#[test]
fn corrupt_impt_chunk_surfaces_chunk_decode_error() {
    // A 1-byte ImpT payload cannot hold the 4-byte count word, so
    // erly-beam's import decoder returns Err, wrapped as
    // ChunkDecode { table: "ImpT", .. } by `disassemble`.
    let bytes = with_named_chunk_payload(SMOKE, b"ImpT", &[0x00]);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::ChunkDecode { table: "ImpT", .. })
    ));
}

#[test]
fn chunk_decode_preserves_typed_beam_error_source() {
    use std::error::Error;

    // A 1-byte ImpT payload cannot hold the 4-byte count word, so
    // erly-beam's index-table decoder returns
    // BeamError::IndexTableMalformed. disassemble wraps it as
    // ChunkDecode with the typed BeamError as the error source; the
    // source chain must survive (not be flattened into a String) so a
    // caller can downcast to the underlying BeamError.
    let bytes = with_named_chunk_payload(SMOKE, b"ImpT", &[0x00]);
    let err = disasm_bytes(&bytes).expect_err("corrupt ImpT should fail");

    let source = err.source().expect("ChunkDecode carries a typed source");
    let beam_err = source
        .downcast_ref::<erly_beam::BeamError>()
        .expect("source downcasts to BeamError");
    assert!(matches!(
        beam_err,
        erly_beam::BeamError::IndexTableMalformed
    ));
}

#[test]
fn corrupt_line_chunk_surfaces_chunk_decode_error() {
    // A 1-byte Line payload cannot hold the Line chunk header;
    // erly-beam's line decoder returns Err, wrapped as
    // ChunkDecode { table: "Line", .. } by `disassemble`.
    // The smoke fixture has a Line chunk (OTP 29 default).
    let bytes = with_named_chunk_payload(SMOKE, b"Line", &[0x00]);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::ChunkDecode { table: "Line", .. })
    ));
}

#[test]
fn type_chunk_first_entry_not_any_is_rejected() {
    // OTP's loader rejects a Type chunk whose entry 0 is not the any-type
    // sentinel (beam_file.c: LoadAssert(entries[0].type_union == BEAM_TYPE_ANY)).
    // Patch the fixture's Type chunk to a single concrete-typed entry and
    // confirm disassemble surfaces the typed error before trusting the facts.
    // Payload: version 4 (OTP 29), count 1, one entry whose only primary bit
    // is INTEGER (0x0020) -- not the all-bits any sentinel.
    #[rustfmt::skip]
    let payload = [
        0, 0, 0, 4,     // version 4 (OTP 29)
        0, 0, 0, 1,     // count 1
        0x00, 0x20,     // entry 0: INTEGER only (not ANY)
    ];
    let bytes = with_named_chunk_payload(SMOKE, b"Type", &payload);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedTypeChunk { .. })
    ));
}

// ---------------------------------------------------------------------
// CInf `source` resolution.
//
// `beam_disasm.erl` names module-source line locations with
// `filename:basename(proplists:get_value(source, CompInfo, ""))`. Only
// *absence* defaults to `""`. Substituting `""` for a malformed value
// would fabricate an empty `SourceLocation.file` for every line in the
// module, so each malformed shape is a typed error instead.
//
// OTP is the reference for the absence case, not for the validation:
// `binary_to_term/1` raises badarg on a non-ETF payload and
// `proplists:get_value/3` raises function_clause on a non-list, but
// `filename:basename/1` is liberal about the chardata it flattens (on
// OTP 29 `filename:basename([16#110000])` returns `[1114112]` and
// `filename:basename([97|x])` returns `"ax"`). `erly_etf::decode_string`
// is our validator; what it rejects is surfaced, not swallowed.
// ---------------------------------------------------------------------

/// Rebuild `CORPUS_CORE` with a `CInf` chunk holding `term`. Every
/// `Line` entry in that fixture is `LineFile::Source`, so the resolved
/// filename comes from `CInf`.
fn corpus_with_cinf(term: &erly_etf::Term) -> Vec<u8> {
    with_named_chunk_payload(CORPUS_CORE, b"CInf", &erly_etf::encode_with_prefix(term))
}

fn source_kv(value: erly_etf::Term) -> erly_etf::Term {
    erly_etf::Term::List {
        elements: vec![erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("source")),
            value,
        ])],
        tail: Box::new(erly_etf::Term::Nil),
    }
}

#[test]
fn undecodable_cinf_surfaces_chunk_decode_error() {
    // A 1-byte CInf payload is not an ETF blob. OTP's binary_to_term/1
    // raises badarg here; we surface the typed BeamError from
    // erly-beam rather than resolving the module source to "".
    let bytes = with_named_chunk_payload(CORPUS_CORE, b"CInf", &[0x00]);
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::ChunkDecode { table: "CInf", .. })
    ));
}

#[test]
fn cinf_that_is_not_a_proplist_is_rejected() {
    // proplists:get_value/3 on a non-list raises function_clause.
    let bytes = corpus_with_cinf(&erly_etf::Term::Atom(erly_symbols::Atom::known("nonsense")));
    let error = disasm_bytes(&bytes).expect_err("non-proplist CInf should fail");
    assert!(matches!(
        error,
        DisasmError::MalformedCompileInfo {
            what: "payload is not a proper list",
            ..
        }
    ));
    // The rendered reason states the failed condition and the observed
    // shape as separate clauses, not two stacked predicates.
    assert_eq!(
        error.to_string(),
        "malformed CInf chunk: payload is not a proper list; got atom `nonsense`"
    );
}

#[test]
fn cinf_source_that_is_not_a_string_is_rejected() {
    // `filename:basename(42)` raises function_clause on OTP 29. The
    // interesting part is that this is the *general* shape: the
    // code-point fix only closed the non-ASCII case, and every other
    // malformed `source` still resolved to an empty filename.
    let bytes = corpus_with_cinf(&source_kv(erly_etf::Term::SmallInteger(42)));
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedCompileInfo {
            what: "`source` value is not a string",
            got: erly_beam::disasm::TermDescription::Integer(42),
        })
    ));
}

#[test]
fn cinf_source_improper_list_is_rejected() {
    // A charlist with a non-nil tail is not a string. (OTP's
    // `filename:basename/1` would flatten an atom tail into the name;
    // a decoder must not guess at what the compiler meant.)
    let bytes = corpus_with_cinf(&source_kv(erly_etf::Term::List {
        elements: vec![erly_etf::Term::SmallInteger(b'a')],
        tail: Box::new(erly_etf::Term::Atom(erly_symbols::Atom::known("x"))),
    }));
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedCompileInfo {
            what: "`source` value is not a string",
            ..
        })
    ));
}

#[test]
fn cinf_source_out_of_range_code_point_is_rejected() {
    // 0x110000 is past the Unicode maximum, so it is not a code point
    // any charlist can carry. (OTP's `filename:basename/1` passes it
    // through unvalidated; `decode_string` will not fabricate a char.)
    let bytes = corpus_with_cinf(&source_kv(erly_etf::Term::List {
        elements: vec![erly_etf::Term::Integer(0x0011_0000)],
        tail: Box::new(erly_etf::Term::Nil),
    }));
    assert!(matches!(
        disasm_bytes(&bytes),
        Err(DisasmError::MalformedCompileInfo {
            what: "`source` value is not a string",
            ..
        })
    ));
}

#[test]
fn cinf_without_a_source_key_leaves_the_module_source_unnamed() {
    // The one tolerated absence: `proplists:get_value(source, _, "")`.
    // A `CInf` with other keys and no `source` is well-formed, and
    // OTP names those locations with the empty basename.
    let cinf = erly_etf::Term::List {
        elements: vec![erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(erly_symbols::Atom::known("version")),
            erly_etf::Term::List {
                elements: "8.5"
                    .chars()
                    .map(|c| erly_etf::Term::SmallInteger(c as u8))
                    .collect(),
                tail: Box::new(erly_etf::Term::Nil),
            },
        ])],
        tail: Box::new(erly_etf::Term::Nil),
    };
    let bytes = corpus_with_cinf(&cinf);
    let beam = ParsedBeam::parse(&bytes).expect("fixture should parse as IFF");
    let dis = disassemble(&beam).expect("a CInf without `source` is well-formed");
    let location = dis
        .functions
        .iter()
        .flat_map(|function| &function.instructions)
        .find_map(|instruction| instruction.location.as_ref())
        .expect("fixture has line locations");
    assert_eq!(location.file.as_ref(), "");
}

#[test]
fn func_info_non_atom_module_operand_is_typed_error() {
    // func_info/3 whose module slot carries a `u` value instead of an
    // atom operand: all three slots are {atom, atom, arity} in the
    // declared shape (the module identity itself comes from the atom
    // table), so the stream is malformed rather than silently accepted.
    let mut stream = vec![2, tagged(0, 1), tagged(2, 1), tagged(0, 0)];
    stream.extend(label1());
    let payload = code_with_stream(&stream);
    assert!(matches!(
        disasm_patched(&payload),
        Err(DisasmError::MalformedFunctionStructure { .. })
    ));
}

#[test]
fn string_range_error_display_renders_wide_offset_and_length() {
    // The diagnostic must render the original offset and length without
    // forming their sum: a checked profile would panic on overflow while
    // formatting, and an unchecked one would print a wrapped endpoint.
    let error = DisasmError::StringRangeOutOfRange {
        offset: u64::MAX - 4,
        len: 100,
        available: 8,
    };
    let text = error.to_string();
    assert!(
        text.contains("out of range (StrT has 8 bytes)"),
        "unexpected diagnostic text: {text}"
    );
}

/// Hand-build a minimal executable-shaped BEAM: two atoms, a 20-byte
/// `Code` header declaring two labels, empty `ExpT`/`ImpT` index tables,
/// and the supplied `FunT` payload.
fn executable_beam_with_funt(funt_payload: &[u8]) -> Vec<u8> {
    fn push_chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(id);
        out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        out.extend_from_slice(payload);
        let pad = (4 - payload.len() % 4) % 4;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    let mut atu8 = Vec::new();
    atu8.extend_from_slice(&2u32.to_be_bytes());
    for name in ["mymod", "other"] {
        atu8.push(name.len() as u8);
        atu8.extend_from_slice(name.as_bytes());
    }
    let mut code = Vec::new();
    code.extend_from_slice(&16u32.to_be_bytes()); // SubSize
    code.extend_from_slice(&0u32.to_be_bytes()); // InstructionSet
    code.extend_from_slice(&181u32.to_be_bytes()); // OpcodeMax
    code.extend_from_slice(&2u32.to_be_bytes()); // LabelCount
    code.extend_from_slice(&1u32.to_be_bytes()); // FunctionCount
    // Minimal body: {label,1}, {func_info,mymod,other,0}, {label,2}.
    code.extend_from_slice(&[0x01, 0x10]);
    code.extend_from_slice(&[0x02, 0x12, 0x22, 0x00]);
    code.extend_from_slice(&[0x01, 0x20]);
    let mut empty_index = Vec::new();
    empty_index.extend_from_slice(&0u32.to_be_bytes());

    let mut out = Vec::new();
    push_chunk(&mut out, b"AtU8", &atu8);
    push_chunk(&mut out, b"Code", &code);
    push_chunk(&mut out, b"ExpT", &empty_index);
    push_chunk(&mut out, b"ImpT", &empty_index);
    push_chunk(&mut out, b"StrT", &[]);
    push_chunk(&mut out, b"FunT", funt_payload);
    let form_size = (4 + out.len()) as u32;
    let mut beam = Vec::new();
    beam.extend_from_slice(b"FOR1");
    beam.extend_from_slice(&form_size.to_be_bytes());
    beam.extend_from_slice(b"BEAM");
    beam.extend_from_slice(&out);
    beam
}

/// One 24-byte lambda row: [NameIdx, Arity, Label, Index, NumFree, OldUniq].
fn funt_row(name: u32) -> Vec<u8> {
    let mut row = Vec::new();
    for word in [name, 0, 1, 0, 0, 0] {
        row.extend_from_slice(&word.to_be_bytes());
    }
    row
}

#[test]
fn executable_funt_accepts_complete_rows_beyond_the_count() {
    use erly_beam::disasm::validate_executable_structure;

    // The executable gate resolves the declared rows and rejects a
    // partial tail, while complete unused rows are tolerated (ERTS
    // accepts rows its reader never walks).
    let mut funt = Vec::new();
    funt.extend_from_slice(&1u32.to_be_bytes()); // declared count = 1
    funt.extend_from_slice(&funt_row(1));
    funt.extend_from_slice(&funt_row(2)); // complete unused row
    let bytes = executable_beam_with_funt(&funt);
    let beam = ParsedBeam::parse(&bytes).expect("parses");
    validate_executable_structure(&beam, &[]).expect("complete extra rows validate");
}

#[test]
fn executable_funt_partial_tail_is_rejected() {
    use erly_beam::disasm::validate_executable_structure;

    let mut funt = Vec::new();
    funt.extend_from_slice(&1u32.to_be_bytes()); // declared count = 1
    funt.extend_from_slice(&funt_row(1));
    funt.extend_from_slice(&[0xDE, 0xAD, 0xBE]); // partial trailing row
    let bytes = executable_beam_with_funt(&funt);
    let beam = ParsedBeam::parse(&bytes).expect("parses");
    let error = validate_executable_structure(&beam, &[])
        .expect_err("a partial trailing row must fail structural validation");
    assert!(
        matches!(error, DisasmError::MalformedFunT { .. }),
        "{error:?}"
    );
}

#[test]
fn tooling_funt_walks_every_complete_row() {
    use erly_beam::disasm::disassemble;
    use erly_beam::{Chunk, encode_chunks};

    // Tooling resolution mirrors `beam_disasm_lambdas`: the declared
    // count word is unread and every complete 24-byte row resolves, so
    // two rows behind a count of one yield two lambdas.
    let mut funt = Vec::new();
    funt.extend_from_slice(&1u32.to_be_bytes()); // declared count = 1
    funt.extend_from_slice(&funt_row(1));
    funt.extend_from_slice(&funt_row(2));

    let mut atu8 = Vec::new();
    atu8.extend_from_slice(&2u32.to_be_bytes());
    for name in ["mymod", "other"] {
        atu8.push(name.len() as u8);
        atu8.extend_from_slice(name.as_bytes());
    }
    // Minimal Code: 20-byte header, {label,1}, {func_info,...},
    // {label,2}.
    let mut code = Vec::new();
    code.extend_from_slice(&16u32.to_be_bytes());
    code.extend_from_slice(&0u32.to_be_bytes());
    code.extend_from_slice(&181u32.to_be_bytes());
    code.extend_from_slice(&2u32.to_be_bytes());
    code.extend_from_slice(&1u32.to_be_bytes());
    code.extend_from_slice(&[0x01, 0x10]); // {label,1}
    code.extend_from_slice(&[0x02, 0x12, 0x22, 0x00]); // {func_info,a1,a2,0}
    code.extend_from_slice(&[0x01, 0x20]); // {label,2}

    let mut chunks = vec![
        Chunk {
            id: *b"AtU8",
            data: atu8,
        },
        Chunk {
            id: *b"Code",
            data: code,
        },
        Chunk {
            id: *b"ExpT",
            data: vec![0, 0, 0, 0],
        },
        Chunk {
            id: *b"ImpT",
            data: vec![0, 0, 0, 0],
        },
        Chunk {
            id: *b"StrT",
            data: Vec::new(),
        },
        Chunk {
            id: *b"FunT",
            data: funt.clone(),
        },
    ];
    let bytes = encode_chunks(&chunks).expect("tooling beam encodes");
    let beam = ParsedBeam::parse(&bytes).expect("parses");
    let disassembly = disassemble(&beam).expect("disassembles");
    assert_eq!(disassembly.lambdas.len(), 2, "every complete row resolves");
    assert_eq!(disassembly.lambdas[0].old_index, 0);
    assert_eq!(disassembly.lambdas[1].old_index, 1);

    // A partial trailing row is a malformed table for tooling too.
    funt.extend_from_slice(&[0xDE, 0xAD, 0xBE]);
    for chunk in chunks.iter_mut() {
        if chunk.id == *b"FunT" {
            chunk.data = funt.clone();
        }
    }
    let bytes = encode_chunks(&chunks).expect("tooling beam encodes");
    let beam = ParsedBeam::parse(&bytes).expect("parses");
    let error = disassemble(&beam).expect_err("a partial tail is malformed for tooling");
    assert!(
        matches!(error, DisasmError::MalformedFunT { .. }),
        "{error:?}"
    );
}

#[test]
fn executable_funt_resolves_only_declared_rows() {
    use erly_beam::disasm::{
        ExecutableTables, disassemble_executable, validate_executable_structure,
    };

    // The executable structural gate validates the declared rows, and
    // executable resolution must read only those rows too: a complete
    // extra row naming an out-of-range atom stays unread, matching
    // beam_file.c, which walks exactly the declared count. Resolving
    // every complete row here would surface AtomIndexOutOfRange.
    let mut funt = Vec::new();
    funt.extend_from_slice(&1u32.to_be_bytes()); // declared count = 1
    funt.extend_from_slice(&funt_row(1));
    funt.extend_from_slice(&funt_row(3)); // extra row, atom 3 of 2
    let bytes = executable_beam_with_funt(&funt);
    let beam = ParsedBeam::parse_executable(&bytes).expect("executable index");
    validate_executable_structure(&beam, &[]).expect("declared rows validate");

    let imports = beam.imports().expect("selected imports");
    let literals = beam
        .literals()
        .transpose()
        .expect("selected literals")
        .unwrap_or_default();
    let lines = beam.lines().transpose().expect("selected lines");
    let disassembly = disassemble_executable(
        &beam,
        ExecutableTables {
            imports: &imports,
            literals: &literals,
            lines: lines.as_ref(),
        },
    )
    .expect("unread rows cannot fail executable resolution");
    assert_eq!(disassembly.lambdas.len(), 1);
    assert_eq!(disassembly.lambdas[0].old_index, 0);
}
