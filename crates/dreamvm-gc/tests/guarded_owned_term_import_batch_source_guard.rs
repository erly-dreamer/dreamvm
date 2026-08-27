//! Exact source contract for guarded independently backed imports.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("the guarded source must be readable")
}

#[test]
fn guarded_import_batch_admits_roots_before_consuming_owned_values() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let heap = read(manifest.join("src/heap.rs"));
    let start = heap
        .find("pub fn prepare_guarded_owned_term_import_batch_install<")
        .expect("the purpose-bound guarded import must remain present");
    let tail = &heap[start..];
    let end = tail
        .find("\n    /// Admit complete roots for one rootless")
        .expect("the guarded import source boundary must remain exact");
    let function = &tail[..end];

    for required in [
        "owned: &mut Option<Vec<OwnedTerm>>",
        ".root_scan_identity(lease)",
        "let roots = build(&mut admission)",
        "root_words.try_reserve_exact(roots.len())",
        "owned\n                .take()",
        "OwnedTerm::prepare_same_vm_process_import_batch(",
        "ProcessRegionOwnedTermImportBatchInstaller",
    ] {
        assert!(
            function.contains(required),
            "guarded import must retain `{required}`"
        );
    }

    let inventory = function
        .find("let roots = build(&mut admission)")
        .expect("root inventory must remain explicit");
    let scratch = function
        .find("root_words.try_reserve_exact(roots.len())")
        .expect("root scratch must remain explicit");
    let consume = function
        .find("owned\n                .take()")
        .expect("owned values must have one consuming point");
    assert!(inventory < scratch && scratch < consume);

    for forbidden in [
        "prepare_same_vm_process_cohort_install",
        "ReplacementOwnerExitRoles",
        "OffHeapTerm",
        "ProcessHeap::new",
        ".into_term()",
    ] {
        assert!(
            !function.contains(forbidden),
            "guarded mixed-backing import must not contain `{forbidden}`"
        );
    }

    let gc_scope = read(manifest.join("../../docs/crates/dreamvm-gc.md"));
    let term_scope = read(manifest.join("../../docs/crates/dreamvm-term.md"));
    for required in [
        "`prepare_guarded_owned_term_import_batch_install`",
        "replacement reason with a retained trace",
        "before consuming the independently backed owners",
    ] {
        assert!(
            gc_scope.contains(required),
            "GC scope must retain `{required}`"
        );
    }
    for required in [
        "one-backing cohort law",
        "atomic multi-backing import batch",
    ] {
        assert!(
            term_scope.contains(required),
            "term scope must retain `{required}`"
        );
    }
}
