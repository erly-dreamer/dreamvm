//! Recursive source contract for selected off-VM eval and generated imports.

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
        .expect("dreamvm-sched remains below <workspace>/crates")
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
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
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
fn selected_generated_imports_cross_threads_only_as_typed_sources() {
    let root = workspace_root();
    let derive = read(root.join("crates/dreamvm-nif-derive/src/lib.rs"));
    for required in [
        "Vec<dreamvm_nif::SelectedEncodeSource>",
        "SelectedEncodeSource::from_owned",
        "Vec<dreamvm_nif::SelectedEncodeRecipe>",
        "SelectedEncodeRecipe::try_from_owned",
    ] {
        assert!(
            derive.contains(required),
            "selected generated imports lost {required}"
        );
    }

    let imports = read(root.join("crates/dreamvm-nif/src/imports.rs"));
    assert!(imports.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\npub trait InlineImportHost"
    ));
    assert!(derive.contains("selected {}"));

    let source = read(root.join("crates/dreamvm-nif/src/selected.rs"));
    let carrier = rust_item(&source, "pub struct SelectedEncodeSource");
    assert!(carrier.contains("Box<dyn SelectedEncodeSourceValue>"));
    let value = rust_item(&source, "trait SelectedEncodeSourceValue");
    assert!(value.contains(": Send"));
    assert!(!carrier.contains("PreparedTermBuildPlan"));
}

#[test]
fn selected_eval_fifo_seals_after_admission_and_restores_exact_sources() {
    let root = workspace_root();
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let holder = rust_item(&kernel, "struct PendingSelectedOffVmEval");
    for required in [
        "remaining: Vec<dreamvm_nif::SelectedEncodeSource>",
        "current: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>",
        "arguments: Vec<OwnedTerm>",
        "undef_stacktrace: Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>",
    ] {
        assert!(holder.contains(required), "eval FIFO lost {required}");
    }
    for forbidden in ["OffHeapTerm", "ExecutionWord", "TermRef"] {
        assert!(
            !holder.contains(forbidden),
            "selected eval FIFO gained raw authority: {forbidden}"
        );
    }

    let accept = rust_item(&kernel, "pub(crate) fn accept_selected_off_vm_eval(");
    assert!(accept.contains("pending_selected_off_vm_eval = Some"));
    assert!(!accept.contains(".seal()"));
    let drive = rust_item(&kernel, "pub(crate) fn drive_selected_off_vm_eval(");
    assert!(drive.contains("if !self.has_pending_eval(&pending.alias)"));
    assert!(drive.contains("let recipe = match source.seal_in(self.state().identity_domain())"));
    assert!(drive.contains("OffVmRecoverableOwnedTermBuildFailure::Retry { owned, plan }"));
    assert!(drive.contains("SelectedEvalCompletion::SystemLimit"));

    let restore = rust_item(&kernel, "pub(crate) fn restore_selected_off_vm_eval(");
    assert!(restore.contains("arguments: request.arguments"));
    assert!(restore.contains("remaining: Vec::new()"));
    let cutoff = rust_item(&kernel, "pub(crate) fn selected_host_op_cutoff_active(");
    assert!(cutoff.contains("pending_selected_off_vm_eval.is_some()"));
}

#[test]
fn selected_eval_admission_autoload_and_terminals_are_one_owned_route() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let admission = rust_item(&drain, "fn admit_selected_off_vm_eval(");
    for required in [
        "take_pending_eval(&request.alias)",
        "try_insert_channel_alias",
        "restore_pending_eval(request.alias.clone(), sender)",
        "restore_selected_off_vm_eval(request)",
    ] {
        assert!(
            admission.contains(required),
            "selected eval admission lost {required}"
        );
    }
    assert!(
        admission.find("take_pending_eval").unwrap()
            < admission.find("try_insert_channel_alias").unwrap()
    );

    let continuation = rust_item(&drain, "fn continue_selected_off_vm_eval(");
    for required in [
        "PendingHostApply::Mfa",
        "ApplyResultRoute::EvalAlias",
        "restore_selected_off_vm_eval_after_admission",
        "stage_selected_off_vm_eval_undef",
    ] {
        assert!(
            continuation.contains(required),
            "selected eval continuation lost {required}"
        );
    }
    for forbidden in ["OffHeapTerm", "Term::", "into_term"] {
        assert!(
            !continuation.contains(forbidden),
            "selected eval continuation regained raw authority: {forbidden}"
        );
    }

    let resume = rust_item(
        &drain,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub(super) fn resume_host_apply_after_autoload(",
    );
    assert!(resume.contains("continue_selected_off_vm_eval("));
    assert!(resume.contains("arguments: args"));

    let result = rust_item(
        &drain,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub(super) fn route_transient_apply_result(",
    );
    assert!(result.contains("SelectedEvalCompletion::Return(result)"));
    let exception = rust_item(
        &drain,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub(super) fn route_transient_apply_exception(",
    );
    assert!(exception.contains("SelectedEvalCompletion::Raise"));
    let failure = rust_item(&drain, "fn fail_selected_eval_alias(");
    assert!(failure.contains("SelectedEvalCompletion::SystemLimit"));
}

#[test]
fn selected_node_and_fiber_consumers_never_parse_the_legacy_eval_tuple() {
    let root = workspace_root();
    let node = read(root.join("crates/dreamvm-host-runtime/src/node.rs"));
    for marker in [
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn eval<T, A>(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn eval_mfa<T, A>(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn eval_terms(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn eval_terms_mfa(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn eval_blocking<T, A>(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn eval_mfa_blocking<T, A>(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn eval_terms_blocking(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn eval_terms_mfa_blocking(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn compile_and_load(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn compile_and_load_blocking(",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl BlockingImportHost for Node",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl AsyncImportHost for Node",
    ] {
        let item = rust_item(&node, marker);
        for forbidden in [
            "OffHeapTerm",
            "TermRef",
            "into_raw",
            "from_raw",
            "outcome_of",
        ] {
            assert!(
                !item.contains(forbidden),
                "selected Node item {marker} regained raw authority through {forbidden}"
            );
        }
    }
    let async_eval = rust_item(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    async fn eval_outcome_atoms(",
    );
    for required in [
        "completion_channel()",
        ".request(alias.clone(), sender, module, function, args)",
        "selected_eval_outcome(completion)",
    ] {
        assert!(async_eval.contains(required));
    }
    for forbidden in ["outcome_of", "TermRef", "OffHeapTerm", "ReprView"] {
        assert!(
            !async_eval.contains(forbidden),
            "selected Node eval parses legacy wire through {forbidden}"
        );
    }
    let terminal = rust_item(&node, "fn selected_eval_outcome(");
    for required in [
        "SelectedEvalCompletion::Return(value)",
        "SelectedEvalCompletion::Raise",
        "SelectedEvalCompletion::SystemLimit",
    ] {
        assert!(terminal.contains(required));
    }

    let compile = rust_item(
        &node,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub async fn compile_and_load(",
    );
    for required in [
        "SelectedEncodeSource::from_owned(chars)",
        "selected_compile_form_tokens(tokens)",
        "selected_compile_result(compiled)",
        "selected_validate_loaded_module(loaded, &name)",
    ] {
        assert!(compile.contains(required));
    }
    for forbidden in ["OffHeapTerm", "TermRef", "into_raw", "as_term"] {
        assert!(!compile.contains(forbidden));
    }

    let fiber = read(root.join("crates/dreamvm-fiber/src/handle.rs"));
    let import = rust_item(
        &fiber,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl FiberImportHost for Fiber<'_>",
    );
    assert!(import.contains("Vec<SelectedEncodeRecipe>"));
    assert!(import.contains("self.eval_raw_owned"));
    assert!(import.contains("raised_import_error"));
    assert!(!import.contains("OffHeapTerm"));
}

#[test]
fn focused_real_behavior_and_cancellation_oracles_remain_wired() {
    let root = workspace_root();
    let node_eval = read(root.join("crates/dreamvm-host-runtime/tests/node_eval.rs"));
    for test in [
        "fn eval_blocking_runs_a_real_mfa_and_decodes_the_value()",
        "fn eval_blocking_preserves_exception_class_reason_and_stacktrace()",
        "fn eval_blocking_timeout_reclaims_the_alias_and_runner()",
        "fn eval_terms_async_accepts_different_argument_shapes_and_owns_the_reply()",
    ] {
        assert!(
            node_eval.contains(test),
            "missing real Node eval oracle: {test}"
        );
    }
    let compile = read(root.join("crates/dreamvm-host-runtime/tests/embed_runtime_compile.rs"));
    for test in [
        "fn compile_and_load_async_runs_the_complete_pipeline()",
        "fn compile_and_load_async_surfaces_compiler_errors()",
        "fn compile_and_load_rejects_trailing_tokens_in_both_tiers()",
        "fn node_eval_and_compile_match_pinned_otp_terminal_shapes()",
    ] {
        assert!(
            compile.contains(test),
            "missing real compile oracle: {test}"
        );
    }
    let cancellation =
        read(root.join("crates/dreamvm-host-runtime/src/scheduler_runtime/cancellation_tests.rs"));
    assert!(
        cancellation
            .contains("fn dropping_pending_owned_term_eval_reclaims_its_alias_and_runner()")
    );
}
