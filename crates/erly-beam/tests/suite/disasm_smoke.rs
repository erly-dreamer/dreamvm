//! Real-`.beam` smoke test for erly-beam.
//!
//! Compiled fixture: `tests/fixtures/disasm_smoke.erl`. The committed
//! OTP 28 `.beam` exercises
//! an external call (`lists:reverse/1` -> `Operand::ExtFunc`) and a
//! `case` (`select_val` with a `z=1` list operand).
//!
//! This is not the differential oracle (`disasm_oracle.rs` in this
//! suite compares against committed `beam_disasm:file/1` output); it
//! asserts the structural shape a reader would expect from
//! `beam_disasm:file/1` on the same module.

use std::sync::Arc;

use erly_beam::ParsedBeam;
use erly_beam::disasm::{Operand, disassemble};

const SMOKE: &[u8] = include_bytes!("../fixtures/disasm_smoke.beam");
/// Unlike `disasm_smoke.beam`, whose `Line` chunk names its own file,
/// every `Line` entry here is `LineFile::Source` -- so the resolved
/// `SourceLocation.file` comes from the `CInf` `source` key.
const CORPUS_CORE: &[u8] = include_bytes!("../fixtures/disasm_corpus_core.beam");

#[test]
fn smoke_disassembles_module_and_functions() {
    let beam = ParsedBeam::parse(SMOKE).expect("smoke fixture should parse");
    let dis = disassemble(&beam).expect("smoke fixture should disassemble");

    assert_eq!(dis.module.as_str(), "disasm_smoke");
    // BEAM_FORMAT_NUMBER is always 0.
    assert_eq!(dis.instruction_set, 0);
    // The OTP 28 fixture carries a v3 Type chunk; `disassemble` surfaces its
    // version so a consumer can gate trust over the proven operand types.
    assert_eq!(dis.type_chunk_version, Some(3));

    // Source functions plus the two compiler-emitted module_info/N.
    let names: Vec<(&str, u32)> = dis
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f.arity))
        .collect();
    assert!(names.contains(&("flip", 1)), "flip/1 present: {names:?}");
    assert!(
        names.contains(&("classify", 1)),
        "classify/1 present: {names:?}"
    );
    assert!(
        names.contains(&("module_info", 0)),
        "module_info/0 present: {names:?}"
    );
    assert!(
        names.contains(&("module_info", 1)),
        "module_info/1 present: {names:?}"
    );
}

#[test]
fn flip_resolves_external_call_to_lists_reverse() {
    let beam = ParsedBeam::parse(SMOKE).unwrap();
    let dis = disassemble(&beam).unwrap();

    let flip = dis
        .functions
        .iter()
        .find(|f| f.name.as_str() == "flip" && f.arity == 1)
        .expect("flip/1 present");

    // beam_disasm shows: call_ext_only,1,{extfunc,lists,reverse,1}.
    let ext = flip
        .instructions
        .iter()
        .find(|i| i.op.name == "call_ext_only")
        .expect("flip calls an external function");
    // Wire roles are positional: call_ext_only/2 carries [N, Import],
    // and the resolver places the resolved ExtFunc at operand 1.
    let [arity_operand, ext_operand] = ext.args.as_slice() else {
        panic!("call_ext_only has two operands, got {:?}", ext.args);
    };
    assert!(
        matches!(arity_operand, Operand::U(1)),
        "operand 0 is the call arity, got {arity_operand:?}"
    );
    let Operand::ExtFunc {
        module,
        function,
        arity,
    } = ext_operand
    else {
        panic!("operand 1 is the resolved external call, got {ext_operand:?}");
    };
    assert_eq!(
        (module.as_str(), function.as_str(), *arity),
        ("lists", "reverse", 1)
    );
}

#[test]
fn ext_calls_resolves_gc_bif_to_erlang_length_1() {
    let beam = ParsedBeam::parse(CORPUS_CORE).unwrap();
    let dis = disassemble(&beam).unwrap();

    let ext_calls = dis
        .functions
        .iter()
        .find(|f| f.name.as_str() == "ext_calls" && f.arity == 1)
        .expect("ext_calls/1 present");

    // length/1 lowers to gc_bif1: wire [Fail, Live, Bif, Arg, Dst],
    // and the resolver places the import at operand 2. beam_disasm
    // reports only the bif name atom for gc_bif, so the full MFA is
    // pinned here against the compiler's import table.
    let gc = ext_calls
        .instructions
        .iter()
        .find(|i| i.op.name == "gc_bif1")
        .expect("length(L) lowers to gc_bif1");
    let [fail, live, bif, arg, dst] = gc.args.as_slice() else {
        panic!("gc_bif1 has five operands, got {:?}", gc.args);
    };
    assert!(matches!(fail, Operand::Label(_)), "fail operand: {fail:?}");
    assert!(matches!(live, Operand::U(_)), "live operand: {live:?}");
    let Operand::ExtFunc {
        module,
        function,
        arity,
    } = bif
    else {
        panic!("operand 2 is the resolved BIF import, got {bif:?}");
    };
    assert_eq!(
        (module.as_str(), function.as_str(), *arity),
        ("erlang", "length", 1)
    );
    assert!(matches!(arg, Operand::XReg(_)), "argument operand: {arg:?}");
    assert!(
        matches!(dst, Operand::XReg(_)),
        "destination operand: {dst:?}"
    );
}

#[test]
fn classify_case_lowers_to_select_val_with_a_list_operand() {
    let beam = ParsedBeam::parse(SMOKE).unwrap();
    let dis = disassemble(&beam).unwrap();

    let classify = dis
        .functions
        .iter()
        .find(|f| f.name.as_str() == "classify" && f.arity == 1)
        .expect("classify/1 present");

    let select = classify
        .instructions
        .iter()
        .find(|i| i.op.name == "select_val")
        .expect("the case lowered to select_val");

    // select_val/3: the third operand is the z=1 list of value/label
    // pairs. beam_disasm shows six list elements (3 cases x 2). The
    // exact count depends on the compiler; assert the operand is a
    // non-empty list rather than pinning a brittle count.
    let list = select
        .args
        .iter()
        .find_map(|a| match a {
            Operand::List(items) => Some(items),
            _ => None,
        })
        .expect("select_val carries a z=1 list operand");
    assert!(
        !list.is_empty(),
        "select_val list should carry the case alternatives"
    );
    // Each pair is (value, fail-label); the count is even.
    assert_eq!(list.len() % 2, 0, "select_val list is value/label pairs");
}

#[test]
fn repeated_source_locations_share_one_filename_allocation() {
    let beam = ParsedBeam::parse(SMOKE).unwrap();
    let dis = disassemble(&beam).unwrap();
    let locations: Vec<_> = dis
        .functions
        .iter()
        .flat_map(|function| &function.instructions)
        .filter_map(|instruction| instruction.location.as_ref())
        .collect();
    assert!(locations.len() > 1, "fixture needs repeated line locations");
    assert!(
        locations
            .iter()
            .all(|location| location.file.as_ref() == locations[0].file.as_ref())
    );
    assert!(
        locations
            .iter()
            .all(|location| Arc::ptr_eq(&location.file, &locations[0].file))
    );
}

#[test]
fn complete_funt_preserves_unused_entries_and_distinct_index_words() {
    let beam = ParsedBeam::parse(CORPUS_CORE).expect("corpus fixture should parse");
    let mut funt = beam
        .chunk(b"FunT")
        .expect("corpus fixture has a FunT chunk")
        .data
        .to_vec();
    assert_eq!(
        u32::from_be_bytes(funt[0..4].try_into().unwrap()),
        1,
        "corpus fixture has exactly one referenced lambda entry"
    );
    assert_eq!(funt.len(), 4 + 24, "FunT contains one complete entry");

    // The first entry starts after the count word. Its fourth field is the
    // compiler-assigned Index word. The entry's OldIndex remains its table
    // position, zero, exactly as beam_disasm_lambdas/2 enumerates it.
    funt[16..20].copy_from_slice(&37u32.to_be_bytes());

    // Append a second structurally valid entry without adding a Code operand
    // that references it. Copying the original preserves valid atom, label,
    // arity, and free-variable fields; changing Index keeps the two public
    // entries distinguishable while their old_index values come only from
    // table order.
    let mut unused = funt[4..28].to_vec();
    unused[12..16].copy_from_slice(&91u32.to_be_bytes());
    funt[0..4].copy_from_slice(&2u32.to_be_bytes());
    funt.extend_from_slice(&unused);
    let patched = with_named_chunk_payload(CORPUS_CORE, b"FunT", &funt);

    let beam = ParsedBeam::parse(&patched).expect("patched fixture should parse");
    let dis = disassemble(&beam).expect("patched fixture should disassemble");
    let table_indices: Vec<_> = dis
        .lambdas
        .iter()
        .map(|lambda| (lambda.old_index, lambda.index))
        .collect();
    assert_eq!(table_indices, [(0, 37), (1, 91)]);

    let instruction_lambdas: Vec<_> = dis
        .functions
        .iter()
        .flat_map(|function| &function.instructions)
        .flat_map(|instruction| &instruction.args)
        .filter_map(|operand| match operand {
            Operand::Lambda(lambda) => Some(lambda),
            _ => None,
        })
        .collect();
    assert!(
        instruction_lambdas.iter().any(|lambda| lambda.index == 37),
        "make_fun resolves the patched first FunT entry"
    );
    assert!(
        instruction_lambdas
            .iter()
            .all(|lambda| lambda.old_index == 0),
        "the unreferenced second entry stays out of instruction operands"
    );
}

/// Rebuild `base` with the named chunk's payload replaced. Fixes the
/// chunk size word, the trailing pad, and the IFF form size.
fn with_named_chunk_payload(base: &[u8], name: &[u8; 4], new_payload: &[u8]) -> Vec<u8> {
    let mut pos = 12usize;
    let (hdr, payload_start, old_len) = loop {
        assert!(pos + 8 <= base.len(), "chunk {name:?} not found in fixture");
        let size = u32::from_be_bytes(base[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if &base[pos..pos + 4] == name.as_slice() {
            break (pos, pos + 8, size);
        }
        pos += 8 + size + (4 - size % 4) % 4;
    };

    let mut out = Vec::new();
    out.extend_from_slice(&base[..hdr + 4]);
    out.extend_from_slice(&(new_payload.len() as u32).to_be_bytes());
    out.extend_from_slice(new_payload);
    out.resize(out.len() + (4 - new_payload.len() % 4) % 4, 0);
    out.extend_from_slice(&base[payload_start + old_len + (4 - old_len % 4) % 4..]);

    let form_size = (out.len() - 8) as u32;
    out[4..8].copy_from_slice(&form_size.to_be_bytes());
    out
}

#[test]
fn source_location_file_survives_non_ascii_codepoints() {
    // OTP stores the `source` compile-info value as an Erlang string:
    // a list of *code points*, not UTF-8 bytes. Compiling
    // `/tmp/caf\u{e9}.erl` puts the single integer 233 in the charlist,
    // confirmed against `beam_lib:chunks(File, [compile_info])` on
    // OTP 29. A byte-oriented decoder collects 233 as a lone 0xE9,
    // which is not valid UTF-8, so the whole source path is dropped and
    // `SourceLocation.file` silently falls back to the empty string.
    use erly_etf::Term;
    use erly_symbols::Atom;

    const PATH: &str = "/tmp/caf\u{e9}.erl";

    let charlist = Term::List {
        elements: PATH
            .chars()
            .map(|c| Term::Integer(u32::from(c) as i32))
            .collect(),
        tail: Box::new(Term::Nil),
    };
    let cinf = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(Atom::known("source")),
            charlist,
        ])],
        tail: Box::new(Term::Nil),
    };
    let patched =
        with_named_chunk_payload(CORPUS_CORE, b"CInf", &erly_etf::encode_with_prefix(&cinf));

    let beam = ParsedBeam::parse(&patched).expect("patched fixture should parse");
    let dis = disassemble(&beam).expect("patched fixture should disassemble");
    let location = dis
        .functions
        .iter()
        .flat_map(|function| &function.instructions)
        .find_map(|instruction| instruction.location.as_ref())
        .expect("fixture has line locations");
    // beam_disasm names line locations with
    // `filename:basename(proplists:get_value(source, CompInfo, ""))`, so
    // the tooling projection basenames the stored path; the non-ASCII
    // basename must survive the code-point round trip.
    assert_eq!(location.file.as_ref(), "caf\u{e9}.erl");
}

fn executable_disassembly(
    beam: &ParsedBeam,
) -> Result<erly_beam::disasm::Disassembly, erly_beam::disasm::DisasmError> {
    let imports = beam.imports().expect("selected imports");
    let literals = beam
        .literals()
        .transpose()
        .expect("selected literals")
        .unwrap_or_default();
    let lines = beam.lines().transpose().expect("selected lines");
    erly_beam::disasm::disassemble_executable(
        beam,
        erly_beam::disasm::ExecutableTables {
            imports: &imports,
            literals: &literals,
            lines: lines.as_ref(),
        },
    )
}

#[test]
fn executable_metadata_and_header_are_separate_from_tooling() {
    // The baseline disassembles the executable *index* of the same
    // bytes, so the comparisons below exercise executable selection on
    // both sides. The tooling parse is kept only as the verbatim
    // byte-image source for the mutations.
    let tooling = ParsedBeam::parse(CORPUS_CORE).expect("real compiler fixture");
    let expected = executable_disassembly(
        &ParsedBeam::parse_executable(CORPUS_CORE).expect("executable index of the same fixture"),
    )
    .expect("executable baseline");
    let mut chunks = tooling.to_chunks();
    chunks
        .iter_mut()
        .find(|chunk| &chunk.id == b"CInf")
        .expect("compile metadata")
        .data = b"\x83\x77\x08metadata".to_vec();
    let bytes = erly_beam::encode_chunks(&chunks).expect("fixture metadata mutation");
    let executable = ParsedBeam::parse_executable(&bytes).expect("executable index");
    assert!(matches!(
        disassemble(&executable),
        Err(erly_beam::disasm::DisasmError::MalformedCompileInfo { .. })
    ));
    let decoded =
        executable_disassembly(&executable).expect("arbitrary compile term is reflection data");
    assert_eq!(decoded.functions, expected.functions);
    assert!(
        decoded
            .functions
            .iter()
            .flat_map(|function| &function.instructions)
            .filter_map(|instruction| instruction.location.as_ref())
            .all(|location| location.file.as_ref() == "disasm_corpus_core.erl")
    );
    let mut chunks = tooling.to_chunks();
    let code = &mut chunks
        .iter_mut()
        .find(|chunk| &chunk.id == b"Code")
        .expect("compiler Code")
        .data;
    code[..4].copy_from_slice(&20_u32.to_be_bytes());
    code.splice(20..20, [0; 4]);
    let bytes = erly_beam::encode_chunks(&chunks).expect("extended real Code header");
    let executable = ParsedBeam::parse_executable(&bytes).expect("executable index");
    assert!(matches!(
        disassemble(&executable),
        Err(erly_beam::disasm::DisasmError::UnknownOpcode { num: 0, .. })
    ));
    assert_eq!(
        executable_disassembly(&executable)
            .expect("declared executable header")
            .functions,
        expected.functions
    );
    for size in [0_u32, 12, u32::MAX] {
        let mut chunks = tooling.to_chunks();
        chunks
            .iter_mut()
            .find(|chunk| &chunk.id == b"Code")
            .expect("compiler Code")
            .data[..4]
            .copy_from_slice(&size.to_be_bytes());
        let bytes = erly_beam::encode_chunks(&chunks).expect("invalid declared header");
        let executable = ParsedBeam::parse_executable(&bytes).expect("structural index");
        assert!(matches!(
            executable_disassembly(&executable),
            Err(erly_beam::disasm::DisasmError::InvalidCodeHeaderSize { .. })
        ));
    }
}

#[test]
fn executable_ignored_types_do_not_relax_other_table_references() {
    let original = ParsedBeam::parse(CORPUS_CORE).expect("real compiler fixture");
    for version in [2_u32, 5] {
        let mut chunks = original.to_chunks();
        chunks.retain(|chunk| &chunk.id != b"Type");
        chunks.push(erly_beam::Chunk {
            id: *b"Type",
            data: version.to_be_bytes().to_vec(),
        });
        let bytes = erly_beam::encode_chunks(&chunks).expect("ignored Type body");
        let executable = ParsedBeam::parse_executable(&bytes).expect("structural index");
        let decoded = executable_disassembly(&executable).expect("ignored types use any fallback");
        assert_eq!(decoded.type_chunk_version, Some(version));
        assert_eq!(
            decoded.functions.len(),
            disassemble(&original)
                .expect("tooling baseline")
                .functions
                .len()
        );
        assert!(
            disassemble(&executable).is_err(),
            "tooling version validation stays strict"
        );
    }
    let mut chunks = original.to_chunks();
    chunks
        .iter_mut()
        .find(|chunk| &chunk.id == b"Type")
        .expect("compiler Type")
        .data = 4_u32.to_be_bytes().to_vec();
    let bytes = erly_beam::encode_chunks(&chunks).expect("malformed supported Type");
    let executable = ParsedBeam::parse_executable(&bytes).expect("structural index");
    assert!(matches!(
        executable_disassembly(&executable),
        Err(erly_beam::disasm::DisasmError::MalformedTypeChunk { .. })
    ));

    for id in [*b"LitT", *b"FunT", *b"StrT", *b"ImpT"] {
        let mut chunks = original.to_chunks();
        let entry = chunks
            .iter_mut()
            .find(|chunk| chunk.id == id)
            .expect("referenced compiler table");
        entry.data = if &id == b"ImpT" {
            0_u32.to_be_bytes().to_vec()
        } else {
            Vec::new()
        };
        chunks
            .iter_mut()
            .find(|chunk| &chunk.id == b"Type")
            .expect("compiler Type")
            .data = 5_u32.to_be_bytes().to_vec();
        let bytes = erly_beam::encode_chunks(&chunks).expect("missing referenced contents");
        let executable = ParsedBeam::parse_executable(&bytes).expect("structural index");
        let error = executable_disassembly(&executable)
            .expect_err("ignored types cannot hide missing referenced tables");
        assert!(
            match &id {
                b"LitT" => matches!(
                    error,
                    erly_beam::disasm::DisasmError::LiteralIndexOutOfRange { .. }
                ),
                b"FunT" => matches!(
                    error,
                    erly_beam::disasm::DisasmError::LambdaIndexOutOfRange { .. }
                ),
                b"StrT" => matches!(
                    error,
                    erly_beam::disasm::DisasmError::StringRangeOutOfRange { .. }
                ),
                b"ImpT" => matches!(
                    error,
                    erly_beam::disasm::DisasmError::ImportIndexOutOfRange { .. }
                ),
                _ => unreachable!(),
            },
            "unexpected reference refusal: {error:?}"
        );
    }
}

fn executable_structure(bytes: &[u8]) -> Result<(), erly_beam::disasm::DisasmError> {
    let beam = ParsedBeam::parse_executable(bytes).expect("executable chunk index");
    let literals = beam
        .literals()
        .transpose()
        .expect("fixture literals")
        .unwrap_or_default();
    erly_beam::disasm::validate_executable_structure(&beam, &literals)
}

#[test]
fn executable_structure_does_not_decode_instructions_or_compile_metadata() {
    let beam = ParsedBeam::parse(CORPUS_CORE).expect("compiler module");
    let mut code = beam.chunk(b"Code").expect("Code").data.to_vec();
    code[20] = 0;
    let bytes = with_named_chunk_payload(CORPUS_CORE, b"Code", &code);
    let bytes = with_named_chunk_payload(&bytes, b"CInf", &[131]);
    executable_structure(&bytes).expect("structure precedes instruction and ETF admission");
    assert!(disassemble(&ParsedBeam::parse(&bytes).expect("tooling index")).is_err());
}

#[test]
fn executable_debug_records_preserve_unknown_entries_and_validate_known_roles() {
    // Real compiler siblings; only the debug record payload is constructed to
    // pin role invariants that ordinary compiler output cannot violate.
    let with_debug = |payload: &[u8]| {
        let mut chunks = ParsedBeam::parse(CORPUS_CORE)
            .expect("compiler chunks")
            .to_chunks();
        chunks.push(erly_beam::Chunk {
            id: *b"DbgB",
            data: payload.to_vec(),
        });
        erly_beam::encode_chunks(&chunks).expect("debug mutation")
    };
    let payload = |tail: &[u8]| {
        let mut bytes: Vec<u8> = [1_u32, 1, 2]
            .into_iter()
            .flat_map(u32::to_be_bytes)
            .collect();
        bytes.extend_from_slice(&[4, 0, 0]); // frame of size zero
        bytes.extend_from_slice(tail);
        bytes
    };
    // Unknown kind3 consumes its declared arguments but gives them no roles.
    let unknown = payload(&[4, 0x30, 0x17, 0x20, 0x02, 0x10]);
    executable_structure(&with_debug(&unknown))
        .expect("unknown records are ignored after compact operand validation");
    // Kind1 has the same pair, but nil is not an integer/binary variable name.
    let invalid = payload(&[4, 0x10, 0x17, 0x20, 0x02, 0x10]);
    assert!(matches!(
        executable_structure(&with_debug(&invalid)),
        Err(erly_beam::disasm::DisasmError::MalformedDebugChunk { .. })
    ));
    // A literal index must exist even in an otherwise ignored record.
    let invalid = payload(&[4, 0x30, 0x17, 0x20, 0x47, 0x08, 0xFF, 0x10]);
    // The error reports the literal operand's start in the DbgB payload:
    // 12 header bytes, 3 frame bytes, then call opcode, kind, list marker
    // and count.
    let error = executable_structure(&with_debug(&invalid)).expect_err("literal index 255");
    assert!(
        matches!(
            error,
            erly_beam::disasm::DisasmError::MalformedDebugChunk { offset: 19, .. }
        ),
        "got: {error}"
    );
}
