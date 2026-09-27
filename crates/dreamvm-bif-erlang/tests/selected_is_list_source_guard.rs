//! Source laws for the selected `erlang:is_list/1` authority.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path.as_ref())
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.as_ref().display()))
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-bif-erlang remains below <workspace>/crates")
        .to_path_buf()
}

fn item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn legacy_owning_term_export_is_inverse_gated_as_the_exact_census_cut() {
    let source = read(workspace_root().join("crates/dreamvm-bif-erlang/src/type_tests.rs"));
    let marker = "pub fn bif_is_list(";
    let start = source.find(marker).expect("legacy is_list/1 provider");
    let prefix = source[..start].trim_end();
    assert!(
        prefix.ends_with(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
             #[dreamvm_bif_macro::bif(module = \"erlang\", name = \"is_list\", arity = 1, cost = 1)]"
        ),
        "legacy is_list/1 must remain immediately inverse-gated",
    );
    assert_eq!(
        item(&source, marker).matches("Term").count(),
        2,
        "the legacy argument and return are the exact selected owning-Term census reduction",
    );
}

#[test]
fn selected_provider_is_lexical_nil_or_list_cell_and_anchored() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-bif-erlang/src/type_tests.rs"));
    let selected = item(&source, "pub fn bif_is_list_selected");
    assert!(selected.contains("NativeCall<'call>"));
    assert!(selected.contains("BifArgs<'call>"));
    assert!(selected.contains("LexicalTermClass::Nil | LexicalTermClass::ListCell"));
    assert!(selected.contains("call.return_bool(args, is_list)"));
    assert!(!selected.contains("term: Term"));
    assert!(!selected.contains("Result<Term"));

    let lib = read(root.join("crates/dreamvm-bif-erlang/src/lib.rs"));
    assert!(lib.contains("type_tests::bif_is_list_selected_shim as *const ()"));
}
