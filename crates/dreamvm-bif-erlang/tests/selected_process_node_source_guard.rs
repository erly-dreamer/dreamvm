//! Source and real-fixture guards for the first selected process BIF.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crate directory has a workspace parent")
        .parent()
        .expect("crates directory has a workspace parent")
        .to_path_buf()
}

fn read(relative: &str) -> String {
    fs::read_to_string(workspace().join(relative))
        .unwrap_or_else(|error| panic!("read {relative}: {error}"))
}

fn between<'a>(source: &'a str, start: &str, end: &str) -> &'a str {
    let start = source.find(start).expect("guard start marker exists");
    let end = source[start..]
        .find(end)
        .map(|offset| start + offset)
        .expect("guard end marker exists");
    &source[start..end]
}

#[test]
fn node_selected_body_is_lexical_and_has_no_legacy_shadow() {
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let body = between(
        &process,
        "fn bif_node_0_selected",
        "// ---------------------------------------------------------------------------\n// erlang:ref_to_list",
    );
    assert!(body.contains("NativeCall<'call>"));
    assert!(body.contains("BifArgs<'call>"));
    assert!(body.contains("ProcessBifContext<'_>"));
    assert!(body.contains("return_atom(args, node)"));
    assert!(!body.contains("return_built"));
    assert!(!body.contains("&[Term]"));
    assert!(!body.contains("OffHeapTerm"));

    let default_start = process
        .find("fn bif_node_0(")
        .expect("default node body exists");
    let default_prefix = &process[default_start.saturating_sub(240)..default_start];
    assert!(default_prefix.contains("cfg(not(feature = \"term-heap-kernel-migration\"))"));

    let registration = read("crates/dreamvm-process/src/process_bif.rs");
    assert!(registration.contains("pub type SelectedProcessBifFn = for<'call, 'resident> fn("));
    assert!(registration.contains("pub struct SelectedProcessBifRegistration"));
    assert!(registration.contains("pub struct ProcessBifContext<'resident>"));
    let context = between(
        &registration,
        "pub struct ProcessBifContext<'resident>",
        "/// The process-aware BIF function pointer type.",
    );
    assert!(!context.contains("Term"));
    assert!(!context.contains("Heap"));
}

#[test]
fn one_direct_authority_covers_bif_call_tail_apply_and_nif_routes() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    assert!(!interp.contains("Process(dreamvm_process::ProcessBifIndex)"));

    let bif0 = between(
        &interp,
        "fn op_bif0(\n        &mut self,\n        dest: &ExtFunc",
        "/// gc_bif2",
    );
    assert!(bif0.contains("selected_index(idx)"));
    assert!(bif0.contains("ResidentStatelessBifSite::Bif"));
    assert!(bif0.contains("dispatch_direct_process_bif_x_prefix"));
    assert!(!bif0.contains("prepare_resident_process_bif_x_prefix"));

    let call_chain = between(
        &interp,
        "let process_bif_idx = process_bif_hint",
        "let requires_committed_activation",
    );
    assert!(call_chain.contains("process_bif_table.lookup"));
    assert!(call_chain.contains("if is_tail"));
    assert!(call_chain.contains("ResidentStatelessBifSite::CallExtOnly"));
    assert!(call_chain.contains("ResidentStatelessBifSite::CallExt"));
    assert!(call_chain.contains("dispatch_direct_process_bif_x_prefix"));
    assert!(!call_chain.contains("prepare_resident_process_bif_x_prefix"));

    let nif = between(&interp, "fn op_nif_start_bif_intercept", "/// func_info");
    assert!(nif.contains("process_bif_table.selected_index(idx)"));
    assert!(nif.contains("ResidentStatelessBifSite::NifStartBifIntercept"));
    assert!(nif.contains("dispatch_direct_process_bif_x_prefix"));
    assert!(!nif.contains("prepare_resident_process_bif_x_prefix"));

    let scheduler = read("crates/dreamvm-sched/src/process_kernel.rs");
    assert!(scheduler.contains("settle_running_direct_process_bif"));
    assert!(!scheduler.contains("ResidentBifTarget::Process("));
    assert!(!scheduler.contains("ResidentBifTarget::Process {"));
    assert!(!scheduler.contains("invoke_resident_process_bif"));

    let direct = between(
        &interp,
        "fn dispatch_direct_process_bif(",
        "fn finish_resident_stateless_bif_replay(",
    );
    assert!(direct.contains("invoke_direct_process_bif"));
    assert!(direct.contains("ProcessBifSettlementReady"));
    assert!(!direct.contains("ResidentStatelessBifRequest"));
}

#[test]
fn direct_process_terminal_precedes_effect_and_has_one_cost_path() {
    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let invoke = between(
        &interp,
        "pub fn invoke_direct_process_bif(",
        "fn validate_direct_process_bif_call(",
    );
    assert_eq!(invoke.matches("selected_cost(call.bif, args)").count(), 1);
    assert_eq!(invoke.matches("take_extra_reductions()").count(), 1);
    assert!(!invoke.contains("Vec::"));
    assert!(!invoke.contains("ResidentStatelessBifTermBackend"));

    let prepare = between(
        &interp,
        "fn prepare_direct_process_bif_call(",
        "fn prepare_operand(",
    );
    assert!(prepare.contains("let prepared_destination ="));
    assert!(prepare.contains("prepared_destination,"));
    let publish = between(
        &interp,
        "fn publish_direct_process_bif_word(",
        "pub fn pin_direct_process_bif_argument(",
    );
    assert!(publish.contains("call.prepared_destination"));
    assert!(publish.contains("self.x_regs.capacity() >= required_len"));
    assert!(publish.contains("self.x_regs.resize(required_len, self.nil_word)"));

    let kernel = read("crates/dreamvm-sched/src/process_kernel.rs");
    let settle = between(
        &kernel,
        "pub(crate) fn settle_running_direct_process_bif(",
        "fn prepare_running_process_bif_postpublication_containment(",
    );
    let sync_terminal = settle
        .find("finish_direct_process_bif_return_argument")
        .expect("the synchronous terminal publishes");
    let sync_effect = settle
        .find("commit_running_selected_process_bif_effect")
        .expect("the synchronous effect publishes");
    assert!(sync_terminal < sync_effect);
    assert!(settle.contains("PreparedDirectTerminal::ReturnAtom"));
    assert!(settle.contains("finish_direct_process_bif_return_atom"));
    assert!(settle.contains("PostpublicationIncident"));
    let containment = between(
        &kernel,
        "pub(crate) fn contain_running_process_bif_postpublication(",
        "pub(crate) fn remove_halted(",
    );
    assert!(containment.contains("cancel_direct_process_bif_tail_return"));
    assert!(containment.contains("ExitReason::SystemLimit"));
    assert!(containment.contains("PreparedBeamTerminal::Selected"));
    assert!(!containment.contains("install_running_resident_transaction_failure"));
    assert!(!containment.contains("expect("));
    assert!(!containment.contains("panic!("));

    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let settlement = between(
        &run_loop,
        "Err(InterpError::ProcessBifSettlementReady { completion })",
        "Err(InterpError::ResidentExceptionUnwindRequested { request })",
    );
    let trap = between(
        settlement,
        "Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Trap {",
        "Ok(crate::process_kernel::RunningSelectedProcessBifSettlement::Yield {",
    );
    let arm = trap
        .find("arm_direct_process_bif_trap")
        .expect("the direct ProcessBIF continuation is armed");
    let install = trap
        .find("install_pending_direct_process_bif_trap")
        .expect("the paired direct ProcessBIF future is installed");
    let publish = trap
        .find("commit_running_selected_process_bif_effect")
        .expect("the validated effect is published");
    assert!(arm < install && install < publish);
    let refusal = between(
        trap,
        "if let Err(future) = active_kernel",
        "match active_kernel",
    );
    let abort = refusal
        .find("abort_parked_direct_process_bif_trap")
        .expect("future-seat refusal aborts the paired holder");
    let retire = refusal
        .find("AssertUnwindSafe(|| drop(future))")
        .expect("future-seat refusal contains future retirement");
    let failure = refusal
        .find("install_running_resident_transaction_failure")
        .expect("future-seat refusal installs the defined failure terminal");
    assert!(abort < retire && retire < failure);
    assert!(!trap.contains(".install_pending_trap("));
    assert!(trap.contains("contain_running_process_bif_postpublication"));
    assert!(!trap.contains("StatelessBifDispatchRequested"));
    assert!(!trap.contains("finish_resident_stateless_bif_replay"));
}

#[test]
fn direct_prepublication_failures_unwind_without_replay_or_effect() {
    let process = read("crates/dreamvm-bif-erlang/src/process.rs");
    let cost = between(
        &process,
        "pub fn selected_cost(",
        "fn selected_outcome_contract",
    );
    assert!(cost.contains("catch_unwind"));
    assert!(cost.contains("CostCallbackPanicked"));
    let dispatch = between(&process, "pub fn dispatch_selected", "pub fn dispatch_env");
    assert!(dispatch.contains("PanicAfterTerminal"));
    assert!(dispatch.contains("process.take_effect()"));

    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let invoke = between(
        &interp,
        "pub fn invoke_direct_process_bif(",
        "fn validate_direct_process_bif_call(",
    );
    assert!(invoke.contains("if transaction.is_err()"));
    assert!(invoke.contains("process.take_effect()"));
    let prepare = between(
        &interp,
        "fn prepare_direct_process_bif_call(",
        "fn prepare_operand(",
    );
    assert!(prepare.contains("ResidentStatelessBifFailure::DestinationReservation"));
    let direct = between(
        &interp,
        "fn dispatch_direct_process_bif_x_prefix(",
        "fn finish_resident_stateless_bif_replay(",
    );
    assert!(direct.matches("ProcessBifPrepublicationFailed").count() >= 2);
    assert!(!direct.contains("StatelessBifDispatchFailed"));

    let run_loop = read("crates/dreamvm-sched/src/run_loop/mod.rs");
    let failure = between(
        &run_loop,
        "Err(InterpError::ProcessBifPrepublicationFailed { failure: _ })",
        "Err(InterpError::ResidentExceptionUnwindRequested { request })",
    );
    assert!(failure.contains("install_running_resident_transaction_failure"));
    assert!(failure.contains("continue;"));
    assert!(!failure.contains("settle_running_direct_process_bif"));
    assert!(!failure.contains("finish_resident_stateless_bif_replay"));
}

#[test]
fn direct_fixed_atoms_and_tail_returns_use_their_narrow_terminals() {
    let traits = read("crates/dreamvm-bif-traits/src/selected.rs");
    let return_atom = between(&traits, "pub fn return_atom(", "pub fn return_pid(");
    assert!(return_atom.contains("install_return_atom(value.clone())"));
    assert!(return_atom.contains("return_built(args, &[]"));

    let interp = read("crates/dreamvm-interp/src/lib.rs");
    let backend = between(
        &interp,
        "impl NativeCallBackend for ResidentStatelessBifCallBackend",
        "/// Owned post-call work",
    );
    assert!(backend.contains("direct_fixed_atoms"));
    assert!(backend.contains("ResidentStatelessBifStagedTerminal::ReturnAtom(value)"));
    assert!(interp.contains(
        "ResidentStatelessBifCallBackend::with_prepared_fixed_atom(prepared_fixed_atom)"
    ));
    assert!(!interp.contains("ResidentStatelessBifCallBackend::new(false)"));
    assert!(interp.contains("ResidentStatelessBifCallBackend::new(true)"));

    let advance = between(
        &interp,
        "fn advance_direct_process_bif_call(",
        "pub fn cancel_direct_process_bif_tail_return(",
    );
    assert!(advance.contains("self.direct_tail_return_pending = true"));
    assert!(!advance.contains("call_stack.pop"));
    assert!(!advance.contains("TAIL_TRACE_RETURN_SENTINEL"));

    let prologue = between(
        &interp,
        "if self.process.direct_tail_return_pending",
        "// Sentinel / HO-continuation trapping-tail-call resume",
    );
    assert_eq!(prologue.matches("self.tail_return_step()").count(), 1);
    let attempt = prologue
        .find("let step = match self.tail_return_step()")
        .expect("the direct tail continuation attempts the canonical return");
    let save = prologue
        .find("self.save_dispatch_module()")
        .expect("tail retry saves the exact executable generation");
    let retry = prologue
        .find("return Err(error)")
        .expect("tail retry returns with the continuation armed");
    let clear = prologue
        .find("self.process.direct_tail_return_pending = false")
        .expect("the latch clears only after the return step succeeds");
    assert!(attempt < save && save < retry && retry < clear);
    let tail = between(
        &interp,
        "fn tail_return_step(&mut self)",
        "/// `true` when a CallExt targets `maps:iterator/2`",
    );
    assert_eq!(tail.matches("self.op_return()").count(), 1);

    let canonical = between(&interp, "fn op_return(", "/// send -- send X[1] to X[0]");
    assert!(canonical.contains("APPLY_FUN_RETURN_SENTINEL"));
    assert!(canonical.contains("TAIL_TRACE_RETURN_SENTINEL"));
    assert!(canonical.contains("emit_tail_trace_return_from"));
    assert!(canonical.contains("emit_tail_trace_return_to"));
    assert!(canonical.contains("call_time_return"));
    assert!(canonical.contains("call_memory_return"));

    let direct = between(
        &interp,
        "fn dispatch_direct_process_bif(",
        "fn finish_resident_stateless_bif_replay(",
    );
    assert_eq!(direct.matches("invoke_direct_process_bif").count(), 1);
    assert!(!direct.contains("call_stack.pop"));
}

#[test]
fn committed_named_node_fixture_exercises_a_real_node_zero_call() {
    let root = workspace();
    let source =
        fs::read_to_string(root.join("crates/dreamvm-test-fixtures/sources/named_boot_probe.erl"))
            .expect("read named node fixture source");
    assert!(source.contains("{node(), is_alive()"));

    let beam = fs::read(root.join("crates/dreamvm-test-fixtures/fixtures/named_boot_probe.beam"))
        .expect("read committed named node fixture");
    assert!(beam.starts_with(b"FOR1"));
    assert!(beam.windows(b"node".len()).any(|window| window == b"node"));
}
