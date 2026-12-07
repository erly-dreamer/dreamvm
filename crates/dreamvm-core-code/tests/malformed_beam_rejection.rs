//! Focused malformed-input controls for DREAM's loader, each asserting a
//! typed error on one encoded case.
//!
//! Each case assembles a one-function `.beam` around a single instruction, using
//! the compact term encoding of OTP's `beam_asm`, and loads it the way
//! `code:load_binary/3` would. A control module with the same frame loads, so each
//! rejection is caused by the instruction under test. The accepted bounds and
//! rejections take OTP's loader source as their authority (`beam_file.c`
//! allocation lists and FunT rows, `asm_load.c` labels, and the `ops.tab`
//! predicates that find no instruction for an odd-length pair list); live
//! comparison against OTP itself belongs to the differential suites.

#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_panics_doc)]

use dreamvm_core_code::beam_loader::{BeamLoadError, load_beam_module};
use dreamvm_core_word::AtomTable;

const TAG_U: u8 = 0;
const TAG_I: u8 = 1;
const TAG_A: u8 = 2;
const TAG_X: u8 = 3;
const TAG_F: u8 = 5;

const OP_LABEL: u8 = 1;
const OP_FUNC_INFO: u8 = 2;
const OP_INT_CODE_END: u8 = 3;
const OP_CALL: u8 = 4;
const OP_ALLOCATE: u8 = 12;
const OP_ALLOCATE_HEAP: u8 = 13;
const OP_TEST_HEAP: u8 = 16;
const OP_DEALLOCATE: u8 = 18;
const OP_RETURN: u8 = 19;
const OP_SELECT_VAL: u8 = 59;
const OP_JUMP: u8 = 61;
const OP_MOVE: u8 = 64;
const OP_PUT_RECORD: u8 = 189;
const OPCODE_MAX: u32 = 189;

/// `beam_asm:encode/2`: one tagged operand.
fn enc(tag: u8, n: u64) -> Vec<u8> {
    if n < 16 {
        return vec![((n as u8) << 4) | tag];
    }
    if n < 2048 {
        return vec![(((n >> 3) as u8) & 0xE0) | 0x08 | tag, n as u8];
    }
    let mut bytes: Vec<u8> = n
        .to_be_bytes()
        .into_iter()
        .skip_while(|&b| b == 0)
        .collect();
    if bytes[0] & 0x80 != 0 {
        bytes.insert(0, 0);
    }
    let mut out = vec![(((bytes.len() - 2) as u8) << 5) | 0x18 | tag];
    out.extend(bytes);
    out
}

/// An extended list (`{z,1}`) of already-encoded operands.
fn list(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![0x17];
    out.extend(enc(TAG_U, items.len() as u64));
    items.iter().for_each(|item| out.extend(item));
    out
}

/// An allocation list (`{z,3}`) of `(kind, count)` entries: 0 words, 1 floats, 2 funs.
fn alloc_list(entries: &[(u64, u64)]) -> Vec<u8> {
    let mut out = vec![0x37];
    out.extend(enc(TAG_U, entries.len() as u64));
    for &(kind, count) in entries {
        out.extend(enc(TAG_U, kind));
        out.extend(enc(TAG_U, count));
    }
    out
}

fn op(opcode: u8, args: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![opcode];
    args.iter().for_each(|arg| out.extend(arg));
    out
}

fn chunk(out: &mut Vec<u8>, id: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(id);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out.extend(std::iter::repeat_n(0, (4 - payload.len() % 4) % 4));
}

/// A FunT row: function atom, total arity, label, index, free count, old uniq.
type FunRow = [u32; 6];

/// Module `m` exporting `f/0` at label 2, whose body is `body` after `label 2`.
/// Labels 1 and 2 frame the function; `label_count` is the `Code` header's count.
fn module(body: &[Vec<u8>], label_count: u32, funt: &[FunRow], recs: Option<&[u8]>) -> Vec<u8> {
    let mut code = Vec::new();
    for word in [16, 0, OPCODE_MAX, label_count, 1] {
        code.extend_from_slice(&u32::to_be_bytes(word));
    }
    code.extend(op(OP_LABEL, &[enc(TAG_U, 1)]));
    code.extend(op(
        OP_FUNC_INFO,
        &[enc(TAG_A, 1), enc(TAG_A, 2), enc(TAG_U, 0)],
    ));
    code.extend(op(OP_LABEL, &[enc(TAG_U, 2)]));
    body.iter().for_each(|insn| code.extend(insn));
    code.push(OP_INT_CODE_END);

    let mut atoms = 2u32.to_be_bytes().to_vec();
    for name in [b"m", b"f"] {
        atoms.push(1);
        atoms.extend_from_slice(name);
    }
    let mut exports = 1u32.to_be_bytes().to_vec();
    for word in [2u32, 0, 2] {
        exports.extend_from_slice(&word.to_be_bytes());
    }

    let mut chunks = Vec::new();
    chunk(&mut chunks, b"AtU8", &atoms);
    chunk(&mut chunks, b"Code", &code);
    chunk(&mut chunks, b"StrT", &[]);
    chunk(&mut chunks, b"ImpT", &0u32.to_be_bytes());
    chunk(&mut chunks, b"ExpT", &exports);
    if !funt.is_empty() {
        let mut rows = (funt.len() as u32).to_be_bytes().to_vec();
        funt.iter()
            .flatten()
            .for_each(|word| rows.extend_from_slice(&word.to_be_bytes()));
        chunk(&mut chunks, b"FunT", &rows);
    }
    if let Some(recs) = recs {
        chunk(&mut chunks, b"Recs", recs);
    }
    let mut out = b"FOR1".to_vec();
    out.extend_from_slice(&((4 + chunks.len()) as u32).to_be_bytes());
    out.extend_from_slice(b"BEAM");
    out.extend(chunks);
    out
}

fn load(body: &[Vec<u8>]) -> Result<(), BeamLoadError> {
    load_beam_module(&module(body, 3, &[], None), &AtomTable::with_bootstrap()).map(|_| ())
}

fn ret() -> Vec<u8> {
    op(OP_RETURN, &[])
}

fn malformed(result: Result<(), BeamLoadError>) -> &'static str {
    match result {
        Err(BeamLoadError::MalformedOperand { detail, .. }) => detail,
        other => panic!("expected MalformedOperand, got {other:?}"),
    }
}

#[test]
fn the_control_frame_loads() {
    load(&[ret()]).expect("the bare frame is a valid module");
}

#[test]
fn allocation_lists_follow_otp_bounds_and_a_large_need_stays_admitted() {
    let test_heap = |list: Vec<u8>| op(OP_TEST_HEAP, &[list, enc(TAG_U, 0)]);
    // `marshal_allocation_list`: at most three entries.
    let four = alloc_list(&[(0, 1), (0, 1), (1, 1), (2, 1)]);
    assert_eq!(
        malformed(load(&[test_heap(four), ret()])),
        "allocation list longer than three entries"
    );
    // Each count below `i32::MAX / 3`.
    let huge = alloc_list(&[(0, i32::MAX as u64 / 3 + 1)]);
    assert_eq!(
        malformed(load(&[test_heap(huge), ret()])),
        "allocation count out of range"
    );
    // A weighted total of at most `i32::MAX` (floats and funs are two words each).
    let max = i32::MAX as u64 / 3;
    let total = alloc_list(&[(0, max), (1, max), (2, max)]);
    assert_eq!(
        malformed(load(&[test_heap(total), ret()])),
        "allocation list total out of range"
    );
    // An unknown kind is not an allocation list at all.
    let unknown = alloc_list(&[(3, 1)]);
    assert!(matches!(
        load(&[test_heap(unknown), ret()]),
        Err(BeamLoadError::Disasm(_))
    ));
    // OTP loads a need beyond 16 bits; DREAM keeps it whole rather than clamping.
    let large = alloc_list(&[(0, 100_000), (1, 7)]);
    load(&[test_heap(large.clone()), ret()]).expect("test_heap with a large need loads");
    let allocate_heap = op(OP_ALLOCATE_HEAP, &[enc(TAG_U, 1), large, enc(TAG_U, 0)]);
    let deallocate = op(OP_DEALLOCATE, &[enc(TAG_U, 1)]);
    // The large form takes two instructions; the following jump's label must
    // still resolve during load.
    let after = [
        allocate_heap,
        op(OP_JUMP, &[enc(TAG_F, 3)]),
        op(OP_LABEL, &[enc(TAG_U, 3)]),
        deallocate,
        ret(),
    ];
    load_beam_module(&module(&after, 4, &[], None), &AtomTable::with_bootstrap())
        .expect("allocate_heap with a large need loads");
}

#[test]
fn values_beyond_an_instruction_field_fail_instead_of_truncating() {
    let allocate = op(OP_ALLOCATE, &[enc(TAG_U, 70_000), enc(TAG_U, 0)]);
    assert!(matches!(
        load(&[allocate, ret()]),
        Err(BeamLoadError::ImplementationLimit {
            op: "allocate",
            what: "stack need"
        })
    ));
}

#[test]
fn odd_length_pair_lists_are_rejected() {
    let select = op(
        OP_SELECT_VAL,
        &[
            enc(TAG_X, 0),
            enc(TAG_F, 1),
            list(&[enc(TAG_I, 1), enc(TAG_F, 2), enc(TAG_I, 2)]),
        ],
    );
    assert_eq!(malformed(load(&[select, ret()])), "odd-length pair list");
    // put_record Fail Id Src Dst Live Updates, updating x0 with `f := x0, m`.
    let put_record = op(
        OP_PUT_RECORD,
        &[
            enc(TAG_F, 0),
            enc(TAG_A, 1),
            enc(TAG_X, 0),
            enc(TAG_X, 0),
            enc(TAG_U, 1),
            list(&[enc(TAG_A, 2), enc(TAG_X, 0), enc(TAG_A, 1)]),
        ],
    );
    assert_eq!(
        malformed(load(&[put_record, ret()])),
        "odd-length pair list"
    );
}

#[test]
fn native_record_fields_are_assigned_once() {
    // put_record updating x0 with `m := x0, f := x0, m := x0`: OTP's validator rejects repeated keys.
    let put_record = |fields: &[u64]| {
        let pairs: Vec<Vec<u8>> = fields
            .iter()
            .flat_map(|&f| [enc(TAG_A, f), enc(TAG_X, 0)])
            .collect();
        op(
            OP_PUT_RECORD,
            &[
                enc(TAG_F, 0),
                enc(TAG_A, 1),
                enc(TAG_X, 0),
                enc(TAG_X, 0),
                enc(TAG_U, 1),
                list(&pairs),
            ],
        )
    };
    assert!(load(&[put_record(&[1, 2]), ret()]).is_ok());
    assert_eq!(
        malformed(load(&[put_record(&[1, 2, 1]), ret()])),
        "repeated record field"
    );
}

#[test]
fn creating_a_record_needs_its_local_definition() {
    // put_record with `[]` as the source creates record `m`, which no Recs defines.
    let create = op(
        OP_PUT_RECORD,
        &[
            enc(TAG_F, 0),
            enc(TAG_A, 1),
            enc(TAG_A, 0),
            enc(TAG_X, 0),
            enc(TAG_U, 1),
            list(&[]),
        ],
    );
    assert!(matches!(
        load(&[create, ret()]),
        Err(BeamLoadError::MissingLocalRecordDefinition(name)) if name == "m"
    ));
}

#[test]
fn registers_labels_and_arities_out_of_range_are_rejected() {
    let mv = op(OP_MOVE, &[enc(TAG_X, 1024), enc(TAG_X, 0)]);
    assert!(matches!(
        load(&[mv, ret()]),
        Err(BeamLoadError::RegOutOfRange { index: 1024, .. })
    ));
    let jump = op(OP_JUMP, &[enc(TAG_F, 9)]);
    let ten_labels = module(&[jump, ret()], 10, &[], None);
    assert!(matches!(
        load_beam_module(&ten_labels, &AtomTable::with_bootstrap()),
        Err(BeamLoadError::LabelNotFound(9))
    ));
    let call = op(OP_CALL, &[enc(TAG_U, 256), enc(TAG_F, 2)]);
    assert!(matches!(
        load(&[call, ret()]),
        Err(BeamLoadError::ArityOutOfRange { arity: 256, .. })
    ));
}

#[test]
fn labels_are_defined_once_and_below_the_header_count() {
    let again = op(OP_LABEL, &[enc(TAG_U, 2)]);
    assert!(matches!(
        load(&[again, ret()]),
        Err(BeamLoadError::DuplicateLabel(2))
    ));
    let beyond = op(OP_LABEL, &[enc(TAG_U, 3)]);
    assert!(matches!(
        load(&[beyond, ret()]),
        Err(BeamLoadError::LabelOutOfRange { label: 3, count: 3 })
    ));
}

#[test]
fn unknown_opcodes_are_rejected() {
    assert!(matches!(
        load(&[vec![200], ret()]),
        Err(BeamLoadError::Disasm(_))
    ));
}

#[test]
fn funt_rows_name_labels_in_range_and_duplicates_fold_as_otp() {
    let frame = [ret(), op(OP_LABEL, &[enc(TAG_U, 3)]), ret()];
    let beyond: FunRow = [2, 0, 7, 0, 0, 11];
    assert!(matches!(
        load_beam_module(
            &module(&frame, 4, &[beyond], None),
            &AtomTable::with_bootstrap()
        ),
        Err(BeamLoadError::Disasm(_))
    ));
    // `erts_put_fun_entry2`: the first row of an (index, arity) keeps its metadata,
    // the last supplies the code.
    let first: FunRow = [2, 0, 2, 0, 0, 11];
    let last: FunRow = [2, 0, 3, 0, 0, 22];
    // The folded entry position is anchored against a single-row load, whose
    // code target comes from direct label resolution instead of the fold.
    let control = load_beam_module(
        &module(&frame, 4, &[last], None),
        &AtomTable::with_bootstrap(),
    )
    .expect("single FunT row loads");
    assert_eq!(control.lambdas.len(), 1);
    let direct = control.lambdas[0].entry_pc;
    let loaded = load_beam_module(
        &module(&frame, 4, &[first, last], None),
        &AtomTable::with_bootstrap(),
    )
    .expect("duplicate FunT rows load");
    assert_eq!(
        loaded.lambdas.len(),
        2,
        "both FunT rows must survive the fold"
    );
    for lambda in &loaded.lambdas {
        assert_eq!((lambda.old_index, lambda.old_uniq), (0, 11));
        assert_eq!(lambda.entry_pc, direct);
    }
}

#[test]
fn malformed_recs_chunks_are_rejected() {
    let frame = [ret()];
    let recs_error = |recs: &[u8]| match load_beam_module(
        &module(&frame, 3, &[], Some(recs)),
        &AtomTable::with_bootstrap(),
    ) {
        Err(BeamLoadError::RecordChunk(what)) => what,
        other => panic!("expected RecordChunk, got {:?}", other.map(|_| ())),
    };
    assert_eq!(recs_error(&[0, 0]), "truncated Recs header");
    // A full 12-byte header (version, record count, and one more word) of version 99.
    let mut future = 99u32.to_be_bytes().to_vec();
    future.extend_from_slice(&[0; 8]);
    assert_eq!(recs_error(&future), "unsupported Recs version");
}
