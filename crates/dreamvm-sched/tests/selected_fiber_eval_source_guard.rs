//! Source and fixture guards for the selected native-fiber Eval boundary.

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

fn source_between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source
        .find(start)
        .unwrap_or_else(|| panic!("missing source marker: {start}"));
    let end = source[start..]
        .find(end)
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing source end marker: {end}"));
    &source[start..end]
}

#[test]
fn selected_eval_request_retains_only_atoms_recipes_and_deadline() {
    let root = workspace_root();
    let channel = read(root.join("crates/dreamvm-fiber/src/channel.rs"));
    let eval = source_between(
        &channel,
        "    /// Run an MFA in a crash-isolated transient BEAM process.\n    Eval {",
        "    /// `send`: hand a fire-and-forget message out.",
    );

    for required in [
        "module: Atom",
        "function: Atom",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        args: Vec<SelectedEncodeRecipe>",
        "deadline_ms: u64",
    ] {
        assert!(
            eval.contains(required),
            "selected Eval request lost purpose field: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OwnedTerm", "PreparedTermBuildPlan"] {
        assert!(
            !eval.contains(forbidden),
            "selected Eval request gained resident or built authority: {forbidden}"
        );
    }
}

#[test]
fn selected_eval_resume_owns_each_public_result_role() {
    let root = workspace_root();
    let channel = read(root.join("crates/dreamvm-fiber/src/channel.rs"));
    let eval_return = source_between(
        &channel,
        "    /// A crash-isolated BEAM eval returned normally.\n    EvalReturn(",
        "    /// A crash-isolated BEAM eval raised",
    );
    assert!(eval_return.contains("#[cfg(feature = \"term-heap-kernel-migration\")] OwnedTerm"));

    let eval_raised = source_between(
        &channel,
        "    /// A crash-isolated BEAM eval raised, preserving its exception parts.\n    EvalRaised {",
        "    /// The eval deadline elapsed",
    );
    for required in [
        "class: ExceptionClass",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        reason: OwnedTerm",
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n        stacktrace: OwnedTerm",
    ] {
        assert!(
            eval_raised.contains(required),
            "selected Eval exception lost owned role: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OffHeapTerm", "PreparedTermBuildPlan"] {
        assert!(
            !eval_raised.contains(forbidden),
            "selected Eval result gained forbidden authority: {forbidden}"
        );
    }
}

#[test]
fn selected_eval_handle_prepares_before_parking_and_decodes_owned() {
    let root = workspace_root();
    let handle = read(root.join("crates/dreamvm-fiber/src/handle.rs"));
    let eval_mfa = rust_item(
        &handle,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub fn eval_mfa",
    );
    for required in [
        "validate_mfa_arity(target, args.len())?",
        "self.prepare_encode_recipe(arg)",
        "self.eval_atoms_owned(",
        "self.decode_owned(outcome)",
    ] {
        assert!(
            eval_mfa.contains(required),
            "selected eval_mfa lost ownership step: {required}"
        );
    }
    assert!(
        eval_mfa.find("validate_mfa_arity").unwrap()
            < eval_mfa.find("prepare_encode_recipe").unwrap()
    );

    let eval_atoms = rust_item(
        &handle,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn eval_atoms_owned",
    );
    for required in [
        "channel::record_desire(Desire::Eval",
        "self.yielder.suspend(())",
        "Resume::EvalReturn(term) => Ok(term)",
        "Resume::EvalRaised",
    ] {
        assert!(
            eval_atoms.contains(required),
            "selected eval terminal lost step: {required}"
        );
    }
    for forbidden in [
        "OffHeapTerm",
        "TermRef",
        "DecodeRef",
        "from_raw",
        "into_term",
    ] {
        assert!(
            !eval_mfa.contains(forbidden) && !eval_atoms.contains(forbidden),
            "selected Eval handle regained legacy term authority: {forbidden}"
        );
    }
}

#[test]
fn mfa_arity_is_rejected_before_the_scheduler_desire() {
    let root = workspace_root();
    let handle = read(root.join("crates/dreamvm-fiber/src/handle.rs"));
    let validator = rust_item(&handle, "fn validate_mfa_arity(");
    assert!(validator.contains("u64::from(target.arity) == argument_count as u64"));

    let unit = rust_item(&handle, "fn eval_mfa_rejects_wrong_arity_without_parking()");
    assert!(unit.contains("Err(EvalError::ArityMismatch"));
    assert!(unit.contains("desire.is_none()"));
}

#[test]
fn real_otp_fixture_pins_return_raise_timeout_and_owner_exit() {
    let root = workspace_root();
    let bytes = dreamvm_test_fixtures::fixture_bytes("node_eval_probe");
    assert_eq!(bytes.get(..4), Some(b"FOR1".as_slice()));
    assert_eq!(bytes.get(8..12), Some(b"BEAM".as_slice()));
    dreamvm_loader::parse_beam(bytes).expect("node_eval_probe remains a real BEAM fixture");

    let source = read(root.join("crates/dreamvm-test-fixtures/sources/node_eval_probe.erl"));
    for required in [
        "-module(node_eval_probe).",
        "add(A, B) ->\n    A + B.",
        "pair(A, B) ->\n    {A, B}.",
        "boom() ->\n    erlang:error(byebye).",
        "stuck() ->\n    receive\n    after infinity ->",
    ] {
        assert!(
            source.contains(required),
            "real Eval fixture lost OTP behavior: {required}"
        );
    }
    let provenance = read(root.join("crates/dreamvm-test-fixtures/fixtures/.provenance.toml"));
    assert!(provenance.contains("node_eval_probe = \""));

    let oracle = read(root.join("crates/dreamvm-sched/tests/fiber_effects.rs"));
    assert!(oracle.contains("fixture_bytes(\"node_eval_probe\")"));
    for test in [
        "fn fiber_eval_runs_a_real_mfa_and_decodes_its_return()",
        "fn fiber_eval_preserves_a_raised_beam_exception()",
        "fn fiber_eval_timeout_cancels_a_stuck_runner()",
        "fn exiting_a_fiber_cancels_its_in_flight_eval_runner()",
    ] {
        assert!(oracle.contains(test), "missing real Eval oracle: {test}");
    }
}

#[test]
fn selected_eval_build_is_bounded_and_crosses_only_owned_postlease_state() {
    let root = workspace_root();
    let task = read(root.join("crates/dreamvm-sched/src/task.rs"));
    let pending = rust_item(&task, "pub(crate) struct PendingResidentFiberEval");
    for required in [
        "remaining: Option<Vec<dreamvm_nif::SelectedEncodeRecipe>>",
        "current: Option<PendingNativeResidentSendSource>",
        "arguments: Option<Vec<dreamvm_term::OwnedTerm>>",
    ] {
        assert!(
            pending.contains(required),
            "Eval holder lost source: {required}"
        );
    }
    for forbidden in [
        "ExecutionWord",
        "ProcessTermScope",
        "Rootset",
        "OffHeapTerm",
    ] {
        assert!(
            !pending.contains(forbidden),
            "Eval holder gained resident authority: {forbidden}"
        );
    }

    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));
    let prepare = rust_item(
        &kernel,
        "pub(crate) fn prepare_running_selected_fiber_eval(",
    );
    assert_eq!(
        prepare.matches("build_running_native_send_source(").count(),
        1
    );
    assert!(prepare.contains("remaining.pop()"));
    assert!(prepare.contains("PreparedResidentFiberEval"));

    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let postlease = source_between(
        &run_loop,
        "let active_completion = driven",
        "self.drain_spawn_intents();",
    );
    assert!(postlease.contains("PostBeamSlotEffect::FiberEvalStart"));
    assert!(postlease.contains("self.start_selected_fiber_eval(fiber, request)"));
}

#[test]
fn selected_eval_child_import_uses_fresh_zero_root_authority() {
    let root = workspace_root();
    let process = read(root.join("crates/dreamvm-process/src/table.rs"));
    let authority = rust_item(&process, "pub struct SelectedFiberEvalFreshRootAuthority");
    assert!(!authority.contains("ExecutionWord"));
    let terminal = rust_item(&process, "pub fn with_selected_fiber_eval_term_scope");
    for required in [
        "process.status != ProcessStatus::Created",
        "process.execution_root_counts().total() != 0",
        "SelectedFiberEvalFreshRootAuthority",
    ] {
        assert!(
            terminal.contains(required),
            "fresh child lost law: {required}"
        );
    }

    let run_loop = read(root.join("crates/dreamvm-sched/src/run_loop/mod.rs"));
    let spawn = rust_item(
        &run_loop,
        "fn spawn_selected_fiber_eval_runner_after_join<P>(",
    );
    for required in [
        "with_selected_fiber_eval_term_scope",
        "with_selected_fiber_eval_argument_slots",
        "prepare_guarded_owned_term_import_batch_install",
        "reserved.publish_after_join(&mut self.kernel",
    ] {
        assert!(
            spawn.contains(required),
            "child admission lost step: {required}"
        );
    }
    assert!(
        spawn.find("install_import_batch()").unwrap()
            < spawn
                .find("reserved.publish_after_join(&mut self.kernel")
                .unwrap()
    );
    let scope = spawn
        .find("let import = process.with_selected_fiber_eval_term_scope")
        .expect("the private child owns one lexical import scope");
    let install = spawn
        .find("installer.install_import_batch()")
        .expect("the import commits before its heap scope ends");
    let finish = spawn
        .find("match import")
        .expect("the scope returns only a typed terminal");
    assert!(scope < install && install < finish);
    assert!(spawn.contains("|atom: erly_symbols::Atom|"));
    assert!(spawn.contains("SelectedFreshChildImport::Retry"));
}

#[test]
fn selected_eval_route_is_owned_deadline_gated_and_once_only() {
    let root = workspace_root();
    let drain = read(root.join("crates/dreamvm-sched/src/run_loop/drain.rs"));
    let result = rust_item(
        &drain,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    pub(super) fn route_transient_apply_result(",
    );
    assert!(result.contains("self.io.apply_result_routes.remove(&key)"));
    assert!(result.contains("deliver_selected_fiber_eval_return(fiber, result)"));
    let returned = rust_item(&drain, "fn deliver_selected_fiber_eval_return(");
    assert!(returned.contains("now >= *deadline_ms"));
    assert!(returned.contains("FiberDeliver::EvalReturn(result)"));
    assert!(returned.find("set_fiber_park").unwrap() < returned.find("clear_fiber_wake").unwrap());

    let raised = rust_item(&drain, "fn deliver_selected_fiber_eval_raise(");
    for required in [
        "FiberDeliver::EvalRaised",
        "reason",
        "stacktrace",
        "now >= *deadline_ms",
    ] {
        assert!(
            raised.contains(required),
            "raised route lost step: {required}"
        );
    }

    let process = read(root.join("crates/dreamvm-process/src/process.rs"));
    let delivery = rust_item(&process, "pub enum FiberDeliver {");
    assert!(delivery.contains("EvalUnavailable"));
    let wake = rust_item(&drain, "fn resolve_fiber_wake(&mut self, pid: &DreamPid)");
    assert!(wake.contains("FiberDeliver::EvalUnavailable => Resume::EvalUnavailable"));
    let unavailable = rust_item(
        &drain,
        "fn selected_fiber_eval_unavailable_reaches_the_public_resume_once()",
    );
    assert!(unavailable.contains("scheduler.fail_selected_fiber_eval(fiber.clone())"));
    assert!(unavailable.contains("Some(Resume::EvalUnavailable)"));
}
