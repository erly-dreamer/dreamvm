#![forbid(unsafe_code)]
#![allow(missing_docs, clippy::missing_errors_doc, clippy::missing_panics_doc)]

//! The `Line` header's `force_line_counters` flag (`2`) is a compiler-side
//! instruction (`lib/compiler/src/beam_asm.erl`, `line_bits/2`): it selects the
//! `line_counters` coverage mode for the module regardless of how many valid
//! `executable_line` entries the module carries. Pinned OTP 29.1.2 answers
//! `code:get_coverage_mode/1` with `line_counters` and `code:get_coverage/2`
//! with `[]` for `tests/fixtures/empty_cov.beam`, a module whose only form is
//! its `-module` attribute (`flags = 3`, no functions, no executable lines).

use std::path::{Path, PathBuf};

use dreamvm_core_code::CoverageMode;
use dreamvm_core_code::beam_loader::load_beam_module;
use dreamvm_core_word::AtomTable;

fn empty_cov_beam() -> Vec<u8> {
    let path: PathBuf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/empty_cov.beam");
    std::fs::read(&path).expect("tests/fixtures/empty_cov.beam must exist")
}

#[test]
fn forced_line_counters_admits_a_module_without_executable_lines() {
    let atoms = AtomTable::with_bootstrap();
    let module = load_beam_module(&empty_cov_beam(), &atoms)
        .expect("a forced-line-counters module without executable lines must still load");

    let coverage = module
        .coverage
        .as_ref()
        .expect("the forced flag must select line_counters over the default none");
    assert_eq!(coverage.mode, CoverageMode::LineCounters);
    assert!(
        coverage.line_entries.is_empty(),
        "the module carries no executable lines"
    );
    assert!(
        coverage.func_entries.is_empty(),
        "the module defines no tracked functions"
    );
}

#[test]
fn unforced_default_mode_stays_none_for_a_module_without_executable_lines() {
    let atoms = AtomTable::with_bootstrap();
    // The same module bytes still carry flag 3; strip the force bit to model a
    // plain `line_coverage` module with no executable lines and no forced mode.
    let mut bytes = empty_cov_beam();
    let flags_pos = find_line_flags_pos(&bytes).expect("Line chunk with a flags word");
    bytes[flags_pos..flags_pos + 4].copy_from_slice(&1u32.to_be_bytes());

    let module = load_beam_module(&bytes, &atoms)
        .expect("a line-coverage module without executable lines must still load");
    assert!(
        module.coverage.is_none(),
        "without the force flag the default none mode stays none"
    );
}

/// Byte offset of the `Line` chunk header's `flags` word.
fn find_line_flags_pos(bytes: &[u8]) -> Option<usize> {
    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_be_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        if id == b"Line" && size >= 8 {
            return Some(pos + 8 + 4);
        }
        pos += 8 + ((size + 3) & !3);
    }
    None
}
