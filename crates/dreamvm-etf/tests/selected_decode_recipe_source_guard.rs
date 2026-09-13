//! Source authority guard for the selected inbound ETF recipe.
//!
//! The selected runtime compiles a structurally validated `erly_etf::Term`
//! into `SelectedEtfTermBuildRecipe` before the value crosses into the
//! scheduler. This guard keeps that recipe a Send-safe semantic authority: it
//! may retain canonical identities, scalar payloads, and an exact recovered
//! `MagicPayload`, but it must not retain the ETF tree, a DREAM term, an
//! execution word, an off-heap owner, or a destination-local prepared build
//! plan.
//!
//! The companion compiler census pins the other half of the boundary. Recipe
//! compilation borrows its source, walks it iteratively, charges both semantic
//! work and scalar bytes against explicit limits, and preserves dedicated
//! external-fun and local-fun operations. Together these assertions prevent a
//! synchronous owning-term bridge or an unbounded recursive compiler from
//! becoming a second selected decode authority.

#![cfg(feature = "term-heap-kernel-migration")]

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
    assert!(source.contains("BuildOp::MagicReference(reference, payload)"));
    assert!(source.contains("identity_domain.recover_magic_reference(&reference)"));
    assert!(source.contains("builder.magic_reference(reference.clone(), payload.clone())"));
}
