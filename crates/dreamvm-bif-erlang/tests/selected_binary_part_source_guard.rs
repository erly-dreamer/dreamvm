//! Source laws for the selected four-MFA binary-part authority.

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
fn four_legacy_owning_term_exports_are_inverse_gated_as_one_cut() {
    let root = workspace_root();
    let stdlib = read(root.join("crates/dreamvm-bif-erlang/src/stdlib.rs"));
    let binary = read(root.join("crates/dreamvm-bif-erlang/src/binary_mod.rs"));
    let mut owning_term_loci = 0usize;
    for (source, name, module, function, arity) in [
        (&stdlib, "bif_binary_part_2", "erlang", "binary_part", 2),
        (&stdlib, "bif_binary_part_3", "erlang", "binary_part", 3),
        (&binary, "bif_binary_part_mod_2", "binary", "part", 2),
        (&binary, "bif_binary_part_mod_3", "binary", "part", 3),
    ] {
        let route = item(source, &format!("pub fn {name}("));
        owning_term_loci += route.matches("Term").count();
        let prefix = source[..source
            .find(&format!("pub fn {name}("))
            .unwrap_or_else(|| panic!("missing legacy route {name}"))]
            .trim_end();
        let declaration = format!(
            "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n\
             #[dreamvm_bif_macro::bif(module = \"{module}\", name = \"{function}\", arity = {arity}, cost = 1)]"
        );
        assert!(
            prefix.ends_with(&declaration),
            "legacy route {name} must remain immediately inverse-gated",
        );
    }
    assert_eq!(
        owning_term_loci, 14,
        "the four inverse-gated legacy signatures are the exact owning-Term census reduction",
    );
}

#[test]
fn selected_exports_are_lexical_and_binary_wrappers_share_the_erlang_core() {
    let root = workspace_root();
    let stdlib = read(root.join("crates/dreamvm-bif-erlang/src/stdlib.rs"));
    let binary = read(root.join("crates/dreamvm-bif-erlang/src/binary_mod.rs"));
    for (source, name) in [
        (&stdlib, "bif_binary_part_2_selected"),
        (&stdlib, "bif_binary_part_3_selected"),
        (&binary, "bif_binary_part_mod_2_selected"),
        (&binary, "bif_binary_part_mod_3_selected"),
    ] {
        let route = item(source, &format!("pub fn {name}"));
        assert!(route.contains("NativeCall<'call>"));
        assert!(route.contains("BifArgs<'call>"));
        assert!(!route.contains("Term"));
    }
    assert!(
        item(&binary, "pub fn bif_binary_part_mod_2_selected")
            .contains("crate::stdlib::selected_binary_part_2_body(call, args)")
    );
    assert!(
        item(&binary, "pub fn bif_binary_part_mod_3_selected")
            .contains("crate::stdlib::selected_binary_part_3_body(call, args)")
    );
}

#[test]
fn selected_validation_order_matches_erts_binary_part_short_circuits() {
    let stdlib = read(workspace_root().join("crates/dreamvm-bif-erlang/src/stdlib.rs"));
    let two = item(&stdlib, "pub(crate) fn selected_binary_part_2_body");
    assert_order(
        two,
        &[
            "let tuple_arity",
            "args.with_term_ref(0, |subject| subject.bitstring_bit_len())",
            "selected_binary_part_tuple_integer(args, 0)",
            "selected_binary_part_start(start)",
            "selected_binary_part_tuple_integer(args, 1)",
        ],
    );
    let three = item(&stdlib, "pub(crate) fn selected_binary_part_3_body");
    assert_order(
        three,
        &[
            "args.with_term_ref(0, |subject| subject.bitstring_bit_len())",
            "args.with_term_ref(1, |start| start.integer_sign_magnitude())",
            "selected_binary_part_start(start)",
            "args.with_term_ref(2, |length| length.integer_sign_magnitude())",
        ],
    );
    let range = item(&stdlib, "fn selected_binary_part_range(");
    assert_order(
        range,
        &[
            "byte_start.checked_add(byte_len)",
            "!subject_bit_len.is_multiple_of(8)",
            "byte_end > subject_bit_len / 8",
        ],
    );
}
