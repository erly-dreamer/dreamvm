//! Lexical guard for selected yielding-list root ownership.

use std::fs;
use std::path::Path;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("source guard reads tracked UTF-8 source")
}

fn selected_struct<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("#[cfg(feature = \"term-heap-kernel-migration\")]\nstruct {name}");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing selected continuation {name}"));
    let body = &source[start..];
    let open = body.find('{').expect("selected continuation has a body");
    let mut depth = 0usize;
    for (offset, byte) in body[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &body[..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated selected continuation {name}")
}

fn function_body<'a>(source: &'a str, name: &str) -> &'a str {
    let marker = format!("pub fn {name}");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("missing function {name}"));
    let body = &source[start..];
    let open = body.find('{').expect("function has a body");
    let mut depth = 0usize;
    for (offset, byte) in body[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &body[..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated function {name}")
}

#[test]
fn selected_list_continuations_retain_only_opaque_root_ids() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let construction = read(manifest.join("src/construction.rs"));
    let search = read(manifest.join("src/search.rs"));
    let sequence = read(manifest.join("src/sequence.rs"));

    for (source, names) in [
        (
            construction.as_str(),
            &[
                "ReverseContinuation",
                "SuffixContinuation",
                "SubtractContinuation",
            ][..],
        ),
        (
            search.as_str(),
            &["MemberContinuation", "KeyContinuation"][..],
        ),
        (sequence.as_str(), &["SequenceContinuation"][..]),
    ] {
        for name in names {
            let body = selected_struct(source, name);
            assert!(
                body.contains("YieldingRootId"),
                "{name} must retain opaque IDs"
            );
            for forbidden in [
                "Term",
                "ExecutionWord",
                "OffHeapTerm",
                "DetachedTerm",
                "OwnedTerm",
                "OwnedTermCohort",
                "PersistentRoot",
                "SharedFragmentRoot",
                "PersistentMapStore",
                "HamtMapStorage",
                "ResourceRef",
                "Arc<",
            ] {
                assert!(
                    !body.contains(forbidden),
                    "{name} must not retain {forbidden}"
                );
            }
        }
    }

    let selected_resume_count = [&construction, &search, &sequence]
        .into_iter()
        .map(|source| {
            source
                .matches("fn resume(\n        &mut self,\n        context: &mut YieldingResumeContext<'_>")
                .count()
        })
        .sum::<usize>();
    assert_eq!(selected_resume_count, 6);
    for key_outcome in ["Tuple", "Search", "Boolean"] {
        assert!(search.contains(key_outcome));
    }
    assert!(sequence.contains("Small {"));
    assert!(sequence.contains("Big {"));
    assert!(sequence.contains("let head = builder.bigint(next)?;"));
    assert!(construction.contains("YieldingRootSeed::Argument(0)"));
    assert!(construction.contains("YieldingRootSeed::Nil"));
    assert!(search.contains("YieldingEquality::Exact"));
    assert!(search.contains("YieldingEquality::Equivalent"));
}

#[test]
fn selected_feature_forwards_only_to_term_and_error_owners() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo = read(manifest.join("Cargo.toml"));
    let feature = cargo
        .split("term-heap-kernel-migration = [")
        .nth(1)
        .expect("selected list feature exists")
        .split(']')
        .next()
        .expect("selected list feature closes");
    assert!(feature.contains("dreamvm-error/term-heap-kernel-migration"));
    assert!(feature.contains("dreamvm-term/term-heap-kernel-migration"));
    assert!(!feature.contains("dreamvm-process"));
    assert!(!feature.contains("dreamvm-sched"));
}

#[test]
fn selected_test_graph_uses_only_the_oracle_harness_surface() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let cargo = read(manifest.join("Cargo.toml"));
    assert!(cargo.contains(
        "dreamvm-test-harness = { path = \"../dreamvm-test-harness\", default-features = false }"
    ));

    let harness = read(manifest.join("../dreamvm-test-harness/Cargo.toml"));
    assert!(harness.contains("default = [\"runtime\", \"unsafe-arena\"]"));
    assert!(harness.contains("unsafe-arena = [\"runtime\", \"dreamvm/unsafe-arena\"]"));
    for dependency in [
        "dreamvm = { path = \"../dreamvm\", default-features = false, optional = true }",
        "dreamvm-error = { path = \"../dreamvm-error\", optional = true }",
        "dreamvm-interp = { path = \"../dreamvm-interp\", optional = true }",
        "dreamvm-test-fixtures = { path = \"../dreamvm-test-fixtures\", optional = true }",
    ] {
        assert!(
            harness.contains(dependency),
            "minimal oracle harness must not activate {dependency}"
        );
    }
}

#[test]
fn selected_yielding_mfas_use_only_canonical_stateless_admission() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let construction = read(manifest.join("src/construction.rs"));
    let search = read(manifest.join("src/search.rs"));
    let sequence = read(manifest.join("src/sequence.rs"));

    for (source, legacy, selected) in [
        (
            &construction,
            "pub fn bif_reverse_1(",
            "bif_reverse_1_selected",
        ),
        (
            &construction,
            "pub fn bif_reverse_2(",
            "bif_reverse_2_selected",
        ),
        (
            &construction,
            "pub fn bif_suffix_2(",
            "bif_suffix_2_selected",
        ),
        (
            &construction,
            "pub fn bif_subtract_2(",
            "bif_subtract_2_selected",
        ),
        (&search, "pub fn bif_member_2(", "bif_member_2_selected"),
        (&search, "pub fn bif_keyfind_3(", "bif_keyfind_3_selected"),
        (
            &search,
            "pub fn bif_keysearch_3(",
            "bif_keysearch_3_selected",
        ),
        (
            &search,
            "pub fn bif_keymember_3(",
            "bif_keymember_3_selected",
        ),
        (&sequence, "pub fn bif_seq_2(", "bif_seq_2_selected"),
        (&sequence, "pub fn bif_seq_3(", "bif_seq_3_selected"),
    ] {
        let prefix = source
            .split(legacy)
            .next()
            .expect("legacy yielding entry exists");
        let legacy_attributes = prefix
            .rsplit_once("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
            .map(|(_, attributes)| attributes)
            .expect("legacy yielding entry is feature-qualified");
        assert!(
            legacy_attributes.starts_with("#[dreamvm_bif_macro::bif(")
                && legacy_attributes.ends_with(")]\n"),
            "legacy yielding entry remains selected-compiled: {legacy}"
        );

        let body = function_body(source, selected);
        assert!(body.contains("NativeCall<'call>"));
        assert!(body.contains("BifArgs<'call>"));
        assert!(body.contains("NativeOutcome<'call>"));
        assert!(!body.contains(": Term"));
    }

    let library = read(manifest.join("src/lib.rs"));
    assert!(library.contains("fn selected_yielding_entries_are_registered()"));
    assert!(library.contains("fn selected_root_only_entries_start_without_term_projection()"));
    assert!(library.contains("entry.native_impl == \"dreamvm-bif-lists\""));
}
