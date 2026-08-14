//! Real-`.beam` smoke test for erly-beam-disasm.
//!
//! Compiled fixture: `tests/fixtures/disasm_smoke.erl`. The committed
//! OTP 28 `.beam` exercises
//! an external call (`lists:reverse/1` -> `Operand::ExtFunc`) and a
//! `case` (`select_val` with a `z=1` list operand).
//!
//! This is NOT the differential oracle (that is a separate later task);
//! it asserts the structural shape a reader would expect from
//! `beam_disasm:file/1` on the same module.

use std::sync::Arc;

use erly_beam_disasm::{Operand, disassemble};
use erly_beam_format::ParsedBeam;

const SMOKE: &[u8] = include_bytes!("fixtures/disasm_smoke.beam");
/// Unlike `disasm_smoke.beam`, whose `Line` chunk names its own file,
/// every `Line` entry here is `LineFile::Source` -- so the resolved
/// `SourceLocation.file` comes from the `CInf` `source` key.
const CORPUS_CORE: &[u8] = include_bytes!("fixtures/disasm_corpus_core.beam");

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

    let resolved = ext
        .args
        .iter()
        .find_map(|a| match a {
            Operand::ExtFunc {
                module,
                function,
                arity,
            } => Some((module.as_str(), function.as_str(), *arity)),
            _ => None,
        })
        .expect("the external-call operand resolved to ExtFunc");

    assert_eq!(resolved, ("lists", "reverse", 1));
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
    assert_eq!(location.file.as_ref(), PATH);
}
