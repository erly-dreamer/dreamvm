#![cfg(feature = "term-heap-kernel-migration")]
//! Source authority guard for the selected inbound ETF recipe.

use std::fs;
use std::path::PathBuf;

fn source() -> String {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(manifest.join("src/selected_decode.rs"))
        .expect("selected ETF decode source is readable")
}

#[test]
fn recipe_storage_is_semantic_and_send_safe() {
    let source = source();
    let recipe_start = source
        .find("pub struct SelectedEtfTermBuildRecipe")
        .expect("recipe declaration exists");
    let recipe_end = source[recipe_start..]
        .find("enum CompileWork")
        .map(|offset| recipe_start + offset)
        .expect("compile work follows recipe declaration");
    let recipe = &source[recipe_start..recipe_end];
    for forbidden in [
        "erly_etf::Term",
        "dreamvm_term::Term",
        "OffHeapTerm",
        "ExecutionWord",
        "PreparedTermBuildPlan",
    ] {
        assert!(
            !recipe.contains(forbidden),
            "recipe storage must not retain {forbidden}"
        );
    }
    assert!(source.contains("assert_send_sync::<SelectedEtfTermBuildRecipe>()"));
}

#[test]
fn compilation_is_borrowed_bounded_and_iterative() {
    let source = source();
    assert!(source.contains("source: &Term"));
    assert!(source.contains("while let Some(step) = work.pop()"));
    assert!(source.contains("semantic_work > limits.maximum_terms"));
    assert!(source.contains("scalar_bytes > maximum"));
    assert!(source.contains("BuildOp::ExternalFun"));
    assert!(source.contains("BuildOp::LocalFun"));
}
