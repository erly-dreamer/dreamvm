//! Structural boundary for selected resident binary-match execution.

use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/rust_source.rs"]
mod rust_source;

use rust_source::{has_immediate_prefix, item as declaration_body, ordered};

fn source(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("guarded Rust source")
}

fn function_body<'a>(source: &'a str, signature: &str, next: &str) -> &'a str {
    source
        .split_once(signature)
        .unwrap_or_else(|| panic!("missing guarded function: {signature}"))
        .1
        .split_once(next)
        .unwrap_or_else(|| panic!("guarded function lost its local boundary: {signature}"))
        .0
}

#[test]
fn selected_binary_match_is_rooted_from_opcode_through_publication() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest
        .parent()
        .and_then(Path::parent)
        .expect("interpreter remains below <workspace>/crates");
    let interp = source(manifest.join("src/lib.rs"));
    let binary = source(manifest.join("src/dispatch/binary.rs"));
    let term =
        source(workspace.join("crates/dreamvm-term/src/execution_word/region_set/storage.rs"));
    let gc = source(workspace.join("crates/dreamvm-gc/src/heap.rs"));
    let sched = source(workspace.join("crates/dreamvm-sched/src/process_kernel.rs"));

    let admission = function_body(
        &interp,
        "fn prepare_resident_binary_match(",
        "\n    #[cfg(feature = \"term-heap-kernel-migration\")]\n    #[allow(clippy::too_many_arguments)]",
    );
    assert!(admission.contains("ResidentBifTarget::BinaryMatch"));
    assert!(admission.contains("reserve_operand_destination(*destination)"));
    assert!(admission.contains("Operand::Register(destination)"));
    assert!(admission.contains(".binary_match = Some(answer)"));

    for operation in [
        "ResidentBinaryMatchOperation::Start",
        "ResidentBinaryMatchOperation::Match",
        "ResidentBinaryMatchOperation::Tail",
        "ResidentBinaryMatchOperation::Position",
        "ResidentBinaryMatchOperation::SetPosition",
        "ResidentBinaryMatchOperation::GetBinary",
        "ResidentBinaryMatchOperation::GetInteger",
        "ResidentBinaryMatchOperation::GetFloat",
        "ResidentBinaryMatchOperation::GetUtf8",
        "ResidentBinaryMatchOperation::GetUtf16",
        "ResidentBinaryMatchOperation::GetUtf32",
    ] {
        assert!(
            interp.contains(operation),
            "missing selected operation: {operation}"
        );
    }

    assert!(interp.contains("PreparedResidentBinaryMatchPlan::Mismatch"));
    assert!(interp.contains("ResidentStatelessBifStagedTerminal::GuardFailed"));
    assert!(interp.contains("finish_resident_binary_match_build"));
    assert!(sched.contains("finish_resident_binary_match_build(target, heap_scope, built)"));
    assert!(gc.contains("pub fn unpack_built_tuple_into_slice("));
    let publication = declaration_body(&interp, "pub fn finish_resident_binary_match_build(");
    assert!(has_immediate_prefix(
        &interp,
        publication,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    #[doc(hidden)]\n    "
    ));
    for required in [
        "holder.generation == target.generation",
        "holder.target == ResidentBifTarget::BinaryMatch",
        "holder.terminal.is_none()",
        ".get_mut(answer.input_count..)",
        ".filter(|outputs| outputs.len() == answer.destinations.len())",
        ".unpack_built_tuple_into_slice(result, outputs)",
        "holder.terminal = Some(ResidentStatelessBifTerminal::Return);",
    ] {
        assert!(
            publication.contains(required),
            "binary publication lost {required}"
        );
    }
    ordered(
        publication,
        &[
            ".get_mut(answer.input_count..)",
            ".filter(|outputs| outputs.len() == answer.destinations.len())",
            ".unpack_built_tuple_into_slice(result, outputs)",
            "holder.terminal = Some(ResidentStatelessBifTerminal::Return);",
        ],
    );
    assert!(!publication.contains(".iter().copied().zip("));

    assert!(term.contains("pub struct PreparedResidentBinaryMatchSource"));
    assert!(term.contains("pub fn prepare_binary_match_source("));
    assert!(term.contains("pub fn binary_match_context("));
    assert!(term.contains("pub fn binary_match_value("));
    assert!(term.contains("pub fn match_bytes("));

    assert!(binary.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\nuse crate::{eval_operand, register_slot_mut, store_register};"
    ));
    for legacy in [
        "pub(crate) fn start_match",
        "pub(crate) fn bs_match",
        "pub(crate) fn get_binary2",
        "pub(crate) fn get_integer2",
        "pub(crate) fn get_float2",
        "pub(crate) fn skip_bits2",
        "pub(crate) fn test_tail2",
        "pub(crate) fn match_string",
        "pub(crate) fn get_utf8",
        "pub(crate) fn skip_utf8",
        "pub(crate) fn skip_utf16",
        "pub(crate) fn skip_utf32",
        "pub(crate) fn get_utf16",
        "pub(crate) fn get_utf32",
    ] {
        let prefix = binary
            .split_once(legacy)
            .unwrap_or_else(|| panic!("missing legacy function: {legacy}"))
            .0;
        assert!(
            prefix.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n"),
            "legacy owning-term function must be absent from selected production: {legacy}",
        );
    }
}
