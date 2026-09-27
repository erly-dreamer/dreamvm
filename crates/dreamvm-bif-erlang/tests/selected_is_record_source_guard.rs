//! Source laws for the coupled selected `erlang:is_record/2,3` authority.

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

fn assert_order(source: &str, markers: &[&str]) {
    let mut prior = None;
    for marker in markers {
        let position = source
            .find(marker)
            .unwrap_or_else(|| panic!("missing ordered source marker: {marker}"));
        if let Some(prior) = prior {
            assert!(prior < position, "{marker} moved before its predecessor");
        }
        prior = Some(position);
    }
}

#[test]
fn two_legacy_owning_term_exports_are_inverse_gated_as_one_cut() {
    let source = read(workspace_root().join("crates/dreamvm-bif-erlang/src/type_tests.rs"));
    let mut owning_term_loci = 0usize;
    for (name, arity) in [("bif_is_record_2", 2), ("bif_is_record_3", 3)] {
        let marker = format!("pub fn {name}(");
        let start = source
            .find(&marker)
            .unwrap_or_else(|| panic!("missing legacy route {name}"));
        let route = item(&source, &marker);
        owning_term_loci += route.matches("Term").count();
        let declaration = format!(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
             #[dreamvm_bif_macro::bif(module = \"erlang\", name = \"is_record\", arity = {arity}, cost = 1)]"
        );
        assert!(
            source[..start].trim_end().ends_with(&declaration),
            "legacy {name} must remain immediately inverse-gated",
        );
    }
    assert_eq!(
        owning_term_loci, 7,
        "the coupled inverse-gated signatures are the exact owning-Term census reduction",
    );
}

#[test]
fn selected_routes_are_lexical_cost_one_and_validate_before_subject_projection() {
    let root = workspace_root();
    let source = read(root.join("crates/dreamvm-bif-erlang/src/type_tests.rs"));
    let two = item(&source, "pub fn bif_is_record_2_selected");
    let three = item(&source, "pub fn bif_is_record_3_selected");

    for (route, arity) in [(two, 2), (three, 3)] {
        assert!(route.contains("NativeCall<'call>"));
        assert!(route.contains("BifArgs<'call>"));
        assert!(!route.contains("term: Term"));
        assert!(!route.contains("Result<Term"));
        let declaration = format!(
            "#[dreamvm_bif_macro::bif(module = \"erlang\", name = \"is_record\", arity = {arity}, cost = 1)]"
        );
        assert!(
            source[..source.find(route).expect("selected route position")]
                .trim_end()
                .ends_with(&declaration),
            "selected is_record/{arity} must remain public constant-cost one",
        );
    }

    assert_order(
        two,
        &["selected_is_record_tag(args)", "args.with_term_ref(0"],
    );
    assert_order(
        three,
        &[
            "selected_is_record_tag(args)",
            "args.with_term_ref(2",
            "selector.as_atom()?",
            "selector.as_small()",
            "args.with_term_ref(0",
        ],
    );
    assert!(two.contains("native_record_identity()?"));
    assert!(three.contains("native_record_identity()?"));

    let lib = read(root.join("crates/dreamvm-bif-erlang/src/lib.rs"));
    for anchor in [
        "type_tests::bif_is_record_2_selected_shim as *const ()",
        "type_tests::bif_is_record_3_selected_shim as *const ()",
    ] {
        assert_eq!(lib.matches(anchor).count(), 1, "selected anchor drifted");
    }
}

#[test]
fn is_record_one_and_default_record_semantics_remain_outside_the_cut() {
    let source = read(workspace_root().join("crates/dreamvm-bif-erlang/src/type_tests.rs"));
    assert!(!source.contains("bif_is_record_1_selected"));
    let one = item(&source, "pub fn bif_is_record_1(");
    assert!(one.contains("term.is_native_record()"));

    let two = item(&source, "pub fn bif_is_record_2(");
    assert!(two.contains("term.is_tuple_record(&tag)"));
    assert!(two.contains("term.as_native_record()"));

    let three = item(&source, "pub fn bif_is_record_3(");
    assert!(three.contains("size_or_module.view()"));
    assert!(three.contains("term.as_native_record()"));
    assert!(three.contains("(OTP_SMALL_MIN..=OTP_SMALL_MAX).contains(&size)"));
}
