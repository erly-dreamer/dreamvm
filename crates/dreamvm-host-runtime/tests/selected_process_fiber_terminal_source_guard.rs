//! Structural guard for the selected ProcessSpec fiber terminal authority.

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
        .expect("dreamvm-host-runtime remains below <workspace>/crates")
        .to_path_buf()
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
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
fn selected_fiber_body_and_public_constructor_carry_only_native_exit_sources() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    assert!(
        process.contains("FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send")
    );
    assert!(process.contains(
        "F: for<'y> FnOnce(&mut Fiber<'y>) -> Result<(), SelectedNativeExitSource> + Send + 'static"
    ));

    let selected = process
        .split("/// A selected fiber body returns one rootless scheduler-buildable terminal.")
        .nth(1)
        .and_then(|source| source.split("// ExitReason ergonomics").next())
        .expect("selected fiber body alias");
    for forbidden in ["ExitReason", "OwnedTerm", "OffHeapTerm", "Term>"] {
        assert!(
            !selected.contains(forbidden),
            "selected fiber body retained forbidden {forbidden}"
        );
    }

    let host = read(root.join("crates/dreamvm-host-runtime/src/lib.rs"));
    assert!(host.contains("pub use dreamvm_node_substrate::SelectedNativeExitSource"));
    assert!(host.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub use dreamvm_process::ExitReason"
    ));
}

#[test]
fn selected_startup_refusal_recovers_the_exact_source_before_resume_construction() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    let fail = rust_item(
        &process,
        "fn fail_initialization(\n        &self,\n        source: SelectedNativeExitSource,",
    );
    assert!(fail.contains("Err(source) =>"));
    assert!(fail.contains("*sender = Some(tx)"));
    assert!(fail.contains("return Err(source)"));
    assert_eq!(fail.matches("fail_initialization_claim(source)").count(), 1);
    assert!(!fail.contains("clone()"));

    let prepare = rust_item(
        &process,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\npub(crate) fn prepare_fiber(\n    body: FiberBody,",
    );
    assert!(prepare.contains("match done_latch.fail_initialization(source)"));
    assert!(prepare.contains("Err(source) => selected_fiber_exit_completion(source)"));
    assert!(prepare.contains("wait_startup_ready_fiber(fib)"));
    assert_eq!(
        prepare
            .matches("selected_fiber_exit_completion(source)")
            .count(),
        2
    );
    let completion = position(prepare, "let completion = match outcome");
    let explicit_recipe = position(prepare, "selected_fiber_exit_completion(source)");
    let wait = position(prepare, "let _ = done_latch.wait_startup_ready_fiber(fib);");
    let return_completion = prepare[wait..]
        .find("\n        completion\n")
        .map(|offset| wait + offset)
        .expect("the selected coroutine returns its locally built completion");
    assert!(completion < explicit_recipe);
    assert!(explicit_recipe < wait);
    assert!(wait < return_completion);
    assert!(!prepare.contains("fail_fiber_initialization"));
    for forbidden in [
        "from_raw",
        "into_raw",
        "exit_outcome",
        "normal_result_term",
        "source.clone()",
        "reason.clone()",
    ] {
        assert!(
            !prepare.contains(forbidden),
            "selected preparation restored forbidden {forbidden}"
        );
    }
}

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected fiber terminal step: {marker}"))
}

#[test]
fn ready_winner_prepares_once_inside_the_resume_context() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    let recipe = rust_item(
        &process,
        "impl dreamvm_error::ResumeRecipe for SelectedFiberExitResumeRecipe",
    );
    assert_eq!(recipe.matches("source.prepare()").count(), 1);
    assert_eq!(
        recipe.matches("context.raise_owned_terms_build(").count(),
        1
    );
    assert!(recipe.contains("SelectedHostSendPreparation::Ready"));
    assert!(recipe.contains("SelectedHostSendPreparation::Retry"));
    assert!(recipe.contains("SelectedHostSendPreparation::Fatal"));
    assert!(recipe.contains("source.retire_with_incident()"));
    assert!(recipe.contains("failure.retirement_incident()"));
    for forbidden in ["Term::", "OffHeapTerm", "from_raw", "into_raw", "clone()"] {
        assert!(
            !recipe.contains(forbidden),
            "selected resume recipe restored forbidden {forbidden}"
        );
    }

    let completion = rust_item(&process, "fn selected_fiber_exit_completion(");
    assert!(completion.contains("source.into_host_send_source()"));
    assert!(completion.contains("TrapCompletion::Resume"));
    assert!(!completion.contains("prepare()"));
}

#[test]
fn selected_fiber_cut_deletes_the_legacy_owned_compatibility_path() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-host-runtime/src/process_tier.rs"));
    assert!(!process.contains("fn fail_fiber_initialization("));
    assert!(!process.contains("fail_fiber_initialization_claim"));

    let child = read(root.join("crates/dreamvm-sched/src/spawn_child.rs"));
    assert!(!child.contains("pub fn fail_fiber_initialization_claim"));
    assert!(!child.contains("fn from_owned(reason: OwnedTerm)"));

    let fiber = read(root.join("crates/dreamvm-fiber/src/future.rs"));
    for forbidden in [
        "FiberResumeRecipe::from_outcome",
        "fn from_exception(",
        "RaiseAtom",
        "selected fiber returned a legacy exception shape",
    ] {
        assert!(
            !fiber.contains(forbidden),
            "selected fiber retained legacy approximation: {forbidden}"
        );
    }
}
