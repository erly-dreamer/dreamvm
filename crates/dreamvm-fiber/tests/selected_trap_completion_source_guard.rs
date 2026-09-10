//! Source guards for the selected fiber trap-completion holder.

use std::fs;
use std::path::PathBuf;

fn crate_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn selected_future_publishes_only_one_consuming_recipe() {
    let source = fs::read_to_string(crate_root().join("src/future.rs")).expect("future source");
    let holder = source
        .split("enum FiberResumeResult")
        .nth(1)
        .and_then(|source| source.split('}').next())
        .expect("selected holder section");

    assert!(source.contains("pub(crate) type FiberFutureOutput = TrapCompletion"));
    assert!(source.contains("type Output = FiberFutureOutput"));
    assert!(source.contains("Poll::Ready(outcome)"));
    assert!(source.contains("pub fn selected_normal_completion() -> TrapCompletion"));
    assert!(holder.contains("ReturnNormal"));
    assert!(holder.contains("RaiseRustPanic"));
    assert!(!holder.contains("RaiseAtom"));
    for forbidden in ["Term,", "Exception,", "OffHeapTerm", "ExecutionWord"] {
        assert!(
            !holder.contains(forbidden),
            "selected fiber completion holder retains forbidden {forbidden}"
        );
    }
}

#[test]
fn selected_recipe_uses_only_destination_scoped_terminals() {
    let source = fs::read_to_string(crate_root().join("src/future.rs")).expect("future source");
    let recipe = source
        .split("impl ResumeRecipe for FiberResumeRecipe")
        .nth(1)
        .and_then(|source| source.split("/// The coroutine shape").next())
        .expect("selected recipe implementation");

    assert!(recipe.contains("context.return_term"));
    assert!(recipe.contains("context.raise_term"));
    assert!(!recipe.contains("context.raise_owned_exception"));
    assert!(!recipe.contains("into_raw"));
    assert!(!recipe.contains("OffHeap"));
    assert!(!source.contains("FiberResumeRecipe::from_outcome"));
    assert!(!source.contains("selected fiber returned a legacy exception shape"));
}

#[test]
fn selected_coroutine_boundary_returns_trap_completion_directly() {
    let source = fs::read_to_string(crate_root().join("src/future.rs")).expect("future source");
    assert!(source.contains("type FiberCoroutine = Coroutine<(), (), TrapCompletion>"));
    assert!(source.contains(
        "F: FnOnce(&corosensei::Yielder<(), ()>, ()) -> TrapCompletion + Send + 'static"
    ));
    assert!(source.contains("F: FnOnce(&mut Fiber) -> TrapCompletion + Send + 'static"));

    let selected_poll = source
        .split("Ok(CoroutineResult::Return(outcome)) => {")
        .nth(1)
        .and_then(|source| source.split("Err(payload) => {").next())
        .expect("selected return poll arm");
    assert!(selected_poll.contains("Poll::Ready(outcome)"));
    for forbidden in ["from_outcome", "from_exception", "Exception", "Term"] {
        assert!(
            !selected_poll.contains(forbidden),
            "selected poll rebuilt a legacy terminal: {forbidden}"
        );
    }
}

#[test]
fn migration_feature_forwards_the_complete_selected_boundary() {
    let manifest = fs::read_to_string(crate_root().join("Cargo.toml")).expect("fiber manifest");
    let scheduler_manifest = fs::read_to_string(crate_root().join("../dreamvm-sched/Cargo.toml"))
        .expect("scheduler manifest");

    assert!(manifest.contains("dreamvm-error/term-heap-kernel-migration"));
    assert!(manifest.contains("dreamvm-resources/term-heap-kernel-migration"));
    assert!(manifest.contains("dreamvm-term/term-heap-kernel-migration"));
    assert!(scheduler_manifest.contains("dreamvm-fiber/term-heap-kernel-migration"));
}
