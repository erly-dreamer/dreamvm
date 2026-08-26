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
