//! Exact source contract for deferred owner-exit reason replacement.

#![cfg(feature = "term-heap-kernel-migration")]

use std::fs;
use std::path::Path;

fn read(path: impl AsRef<Path>) -> String {
    fs::read_to_string(path).expect("the guarded source must be readable")
}

#[test]
fn replacement_reason_fanout_preflights_before_consuming_the_owner() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let heap = read(manifest.join("src/heap.rs"));
    let start = heap
        .find("pub fn fanout_replacement_owner_exit_reason(")
        .expect("the purpose-bound replacement fanout must remain present");
    let tail = &heap[start..];
    let end = tail
        .find("\n#[cfg(feature = \"term-heap-kernel-migration\")]\nenum ProcessOwnedTermProjection")
        .expect("the replacement fanout source boundary must remain exact");
    let function = &tail[..end];

    for required in [
        "ReplacementOwnerExitFanoutRejection::EmptyDestinations",
        "if arity.get() != 1",
        "OwnedTermCohort::reserve_exact_storage(1)",
        "All fallible work ends above this line.",
        "let mut source = Some(reason);",
        ".clone()",
        ".take()",
        "OwnedTermCohort::from_preallocated(storage)",
    ] {
        assert!(
            function.contains(required),
            "replacement fanout must retain `{required}`"
        );
    }

    let terminal = function
        .split("All fallible work ends above this line.")
        .nth(1)
        .expect("the allocation-free terminal marker must remain exact");
    for forbidden in [
        "try_reserve",
        "reserve_exact_storage",
        "ProcessHeap",
        "ExecutionWord",
    ] {
        assert!(
            !terminal.contains(forbidden),
            "post-consume fanout must not contain `{forbidden}`"
        );
    }

    let term_scope = read(manifest.join("../../docs/crates/dreamvm-term.md"));
    let gc_scope = read(manifest.join("../../docs/crates/dreamvm-gc.md"));
    for required in [
        "Resource terms remain valid",
        "Match contexts and non-values",
    ] {
        assert!(
            term_scope.contains(required),
            "term scope must retain `{required}`"
        );
    }
    for required in [
        "`fanout_replacement_owner_exit_reason`",
        "requires a nonempty destination census of one-role cohorts",
        "Existing trace-label roles remain in the prepared",
    ] {
        assert!(
            gc_scope.contains(required),
            "GC scope must retain `{required}`"
        );
    }
}
