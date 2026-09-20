//! Source laws for selected runtime debugger notification delivery.

use std::fs;
use std::path::{Path, PathBuf};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("dreamvm-sched remains below <workspace>/crates")
        .to_path_buf()
}

fn source(path: &str) -> String {
    fs::read_to_string(workspace_root().join(path)).expect("guard source must be readable")
}

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body_start..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body_start + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected debugger send step: {marker}"))
}

#[test]
fn debugger_event_is_retained_by_one_typed_send_continuation() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let task = source("crates/dreamvm-sched/src/task.rs");
    let run_loop = source("crates/dreamvm-sched/src/run_loop/mod.rs");

    let plan = rust_item(&interp, "impl RuntimeDebuggerNotifyAnswer {");
    for expected in [
        "PreparedTermBuildPlan::build(3",
        "builder.existing(mfa)",
        "builder.existing(line)",
        "builder.existing(resume_action)",
        "builder.atom(erly_symbols::Atom::known(\"breakpoint\"))",
        "builder.atom(erly_symbols::Atom::known(\"debugger_event\"))",
    ] {
        assert!(plan.contains(expected), "debugger envelope lost {expected}");
    }

    assert!(task.contains("RuntimeDebuggerUnprepared"));
    assert!(task.contains("RuntimeDebuggerPreparing"));
    assert!(task.contains("RuntimeDebugger(RuntimeDebuggerSendRequest)"));
    assert!(task.contains("RuntimeDebuggerContinue"));
    let requested = position(
        run_loop.as_str(),
        "InterpError::RuntimeDebuggerSendRequested",
    );
    let admitted = position(
        &run_loop[requested..],
        "PendingResidentSend::RuntimeDebuggerUnprepared",
    );
    let settled = position(
        &run_loop[requested..],
        "active_kernel.settle_running_selected_send",
    );
    assert!(admitted < settled);
}

#[test]
fn debugger_send_uses_nif_trace_law_and_preflights_before_detach() {
    let process = source("crates/dreamvm-process/src/resident_ops.rs");
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let prepare = rust_item(&process, "pub fn prepare_exact_resident_nif_send_sources(");
    let reserve_roots = position(prepare, "roots\n            .try_reserve_exact(root_count)");
    let reserve_trace = position(
        prepare,
        "ordinary_trace_messages\n            .try_reserve_exact(ordinary_trace_count)",
    );
    let detach = position(prepare, ".detach_owned_term_cohort(lease, &roots)");
    assert!(reserve_roots < detach && reserve_trace < detach);
    assert!(
        prepare.contains("ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(")
    );
    assert!(prepare.contains("payload, None"));
    assert!(prepare.contains("seq_trace_event: None"));
    assert!(!prepare.contains("seq_trace_token"));

    let settle = rust_item(&kernel, "pub(crate) fn settle_running_selected_send(");
    let runtime = position(settle, "PendingResidentSend::RuntimeDebuggerUnprepared");
    let destination = position(
        &settle[runtime..],
        "self.prepare_selected_send_destination(",
    );
    let dead = position(&settle[runtime..], "PendingResidentSendDestination::Dead");
    let routes = position(&settle[runtime..], "snapshot_selected_message_routes(");
    assert!(destination < dead && dead < routes);
    assert!(settle.contains("prepare_exact_runtime_debugger_send_sources"));
    assert!(settle.contains("seq_trace_event.is_some()"));
    assert!(settle.contains("seq_trace: None"));
}

#[test]
fn debugger_send_revalidates_then_commits_trace_payload_and_result() {
    let interp = source("crates/dreamvm-interp/src/lib.rs");
    let kernel = source("crates/dreamvm-sched/src/process_kernel.rs");
    let finish = rust_item(&kernel, "fn finish_prepared_selected_send(");

    let holder_check = position(finish, "runtime_debugger_send_target(request)");
    let result_prepare = position(finish, "prepare_runtime_debugger_send_completion(");
    let containment = position(
        finish,
        "prepare_running_process_bif_postpublication_containment()",
    );
    let ordinary = position(finish, "for event in ordinary");
    let payload = ordinary + position(&finish[ordinary..], "match payload");
    let result = position(finish, "complete_runtime_debugger_send(");
    assert!(holder_check < result_prepare && result_prepare < containment);
    assert!(containment < ordinary && ordinary < payload && payload < result);

    let prepare = rust_item(&interp, "pub fn prepare_runtime_debugger_send_completion(");
    assert!(prepare.contains("validate_runtime_debugger_send_request(request)?"));
    assert!(prepare.contains("existing(if delivered { \"ok\" } else { \"noproc\" })"));
    assert!(prepare.contains(".atom_word(&atom)"));
    let complete = rust_item(&interp, "pub fn complete_runtime_debugger_send(");
    assert!(complete.contains("validate_runtime_debugger_send_request(&request)"));
    assert!(complete.contains("holder.result = result"));
    assert!(complete.contains("holder.runtime_debugger_notify = None"));

    let abort = rust_item(&interp, "pub fn abort_runtime_debugger_send(");
    assert!(abort.contains("self.resident_stateless_bif = None"));
}
