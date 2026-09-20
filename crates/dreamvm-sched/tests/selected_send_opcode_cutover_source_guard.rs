//! Source laws for the selected `send` opcode cutover.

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

fn cfg_item<'source>(source: &'source str, cfg: &str, marker: &str) -> &'source str {
    let cfg_start = source
        .find(cfg)
        .unwrap_or_else(|| panic!("missing cfg: {cfg}"));
    rust_item(&source[cfg_start..], marker)
}

fn position(source: &str, marker: &str) -> usize {
    source
        .find(marker)
        .unwrap_or_else(|| panic!("missing selected send step: {marker}"))
}

#[test]
fn selected_send_opcode_has_no_legacy_raw_term_tail() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    let selected = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn op_send(",
        "fn op_send(",
    );
    let legacy = cfg_item(
        &interp,
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn op_send(",
        "fn op_send(",
    );

    assert!(selected.contains("decode_selected_send_designator"));
    assert!(selected.contains("selected_process_send_opcode"));
    assert!(!selected.contains("try_selected_port_send_opcode"));
    assert!(legacy.contains("std::mem::replace(&mut self.process.x_regs[0]"));
    assert!(legacy.contains(".deliver_send("));
    assert!(legacy.contains("InterpError::Exception"));

    for forbidden in [
        "Term::",
        "ReprView",
        ".view()",
        ".deliver_send(",
        ".seq_trace_token(",
        "emit_seq_trace_send(",
        "InterpError::Exception",
        "Vec<Term>",
        "std::mem::replace(&mut self.process.x_regs",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected send opcode retains legacy authority: {forbidden}"
        );
    }
}

#[test]
fn selected_send_call_graph_is_recursively_resident() {
    let interp = read(workspace_root().join("crates/dreamvm-interp/src/lib.rs"));
    for marker in [
        "fn decode_selected_send_designator(",
        "fn selected_process_send_opcode(",
        "fn decode_selected_pid(",
        "fn selected_resident_pid(",
        "fn with_selected_resident_term<",
    ] {
        let item = rust_item(&interp, marker);
        for forbidden in [
            "Term::",
            "ReprView",
            ".view()",
            ".deliver_send(",
            ".seq_trace_token(",
            "emit_seq_trace_send(",
            "InterpError::Exception",
            "Vec<Term>",
            "OffHeapTerm",
        ] {
            assert!(
                !item.contains(forbidden),
                "selected send call graph item {marker} retains {forbidden}"
            );
        }
    }

    assert!(interp.matches("self.selected_process_send_opcode(").count() >= 2);
    assert_eq!(
        interp.matches("fn selected_process_send_opcode(").count(),
        1
    );
    assert!(!interp.contains("self.try_selected_port_send_opcode()"));

    let classifier = rust_item(&interp, "fn decode_selected_send_designator(");
    assert!(classifier.contains("Some(dreamvm_process::RegName::Port(target))"));
    assert!(!classifier.contains("Some(RegName::Port(_))"));
    let intercept = cfg_item(
        &interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn try_intercept_send(",
        "fn try_intercept_send(",
    );
    assert!(intercept.contains("SelectedSendTarget::Port"));
    assert!(intercept.contains("selected_process_send_opcode"));
}

#[test]
fn common_send_terminal_prepares_every_phase_before_publication() {
    let kernel = read(workspace_root().join("crates/dreamvm-sched/src/process_kernel.rs"));
    let settle = rust_item(&kernel, "pub(crate) fn settle_running_selected_send(");
    let ordinary = position(settle, "route.prepare_send_trace(recipe)");
    let sequential = position(settle, "route.prepare_seq_trace_send(recipe)");
    let payload = position(settle, "route.prepare_user_message_recover(message)");
    let finish = position(settle, "self.finish_prepared_selected_send(");
    assert!(ordinary < sequential && sequential < payload && payload < finish);
    assert!(settle.contains("RunningResidentSendSettlement::Retry"));
    assert!(settle.contains("PendingResidentSend::Prepared"));
    assert!(settle.contains("validate_selected_send_provider"));
}

#[test]
fn ordinary_send_detach_is_bounded_inventoried_and_resumable() {
    let root = workspace_root();
    let interp = read(root.join("crates/dreamvm-interp/src/lib.rs"));
    let process = read(root.join("crates/dreamvm-process/src/resident_ops.rs"));
    let inventory = read(root.join("crates/dreamvm-sched/src/root_inventory.rs"));
    let kernel = read(root.join("crates/dreamvm-sched/src/process_kernel.rs"));

    assert!(interp.contains("detach: Option<dreamvm_process::ResidentSendSourceDetachSession>"));
    assert!(interp.contains("InterpreterExecutionRootRole::ResidentSendDetach"));
    for marker in [
        "pub fn selected_send_detach_installed(",
        "pub fn install_selected_send_detach(",
        "pub fn with_selected_send_detach_mut<R>(",
        "pub fn take_selected_send_detach(",
        "pub fn charge_selected_send_detach_reductions(",
    ] {
        assert!(
            interp.contains(marker),
            "missing selected send holder API: {marker}"
        );
    }

    let advance = rust_item(
        &inventory,
        "pub(crate) fn advance_exact_resident_send_source_detach(",
    );
    for required in [
        "selected_send_detach_installed(request)",
        "start_exact_resident_send_source_detach(",
        "refresh_exact_resident_send_source_detach_after_collection(",
        "advance_exact_resident_send_source_detach(term_lease, detach)",
        "reserve_exact_resident_send_source_detach_capacity(detach, need)",
        "prepare_exact_resident_send_source_detach_semantic_root(",
        "fulfill_exact_resident_send_source_detach_semantic_root(",
        "finish_exact_resident_send_source_detach(process, term_lease, detach)",
        "RunningResidentSendDetachOutcome::Retry",
        "RunningResidentSendDetachOutcome::Ready",
    ] {
        assert!(
            advance.contains(required),
            "bounded inventory route omits {required}"
        );
    }
    assert!(inventory.contains("ResidentSendDetach => (MutableSlots, \"resident_send_detach\")"));
    assert!(inventory.contains(
        "InterpreterExecutionRootRole::ResidentSendDetach,\n                RootCategory::ResidentSendDetach"
    ));
    assert!(inventory.contains(
        "InterpreterExecutionRootRole::ResidentSendOptions,\n                RootCategory::ResidentSendOptions"
    ));
    assert!(inventory.contains(
        "InterpreterExecutionRootRole::ResidentSendDetach => {\n                    RootCategory::ResidentSendDetach"
    ));

    let settle = rust_item(&kernel, "pub(crate) fn settle_running_selected_send(");
    let bounded = position(settle, "advance_exact_resident_send_source_detach(");
    let publish = position(settle, "route.prepare_send_trace(recipe)");
    assert!(bounded < publish);
    assert!(settle.contains("RunningResidentSendDetachOutcome::Retry"));
    assert!(settle.contains("PendingResidentSend::BeamPreparing"));
    assert!(settle.contains("charge_selected_send_detach_reductions("));
    assert!(!settle.contains("prepare_exact_resident_send_sources("));

    let finish = rust_item(&process, "pub fn finish_exact_resident_send_source_detach(");
    assert!(finish.contains("finish_owned_term_cohort_detach(lease, detach)"));
    assert!(finish.contains("process.commit_resident_seq_trace_for_bounded_send(prepared_token)"));
}

#[test]
fn real_send_differentials_cover_local_alias_remote_trace_and_seq_trace() {
    let root = workspace_root();
    let trace = read(root.join("crates/dreamvm-sched/tests/trace_hooks.rs"));
    assert!(trace.contains("fn send_trace_event_emitted()"));
    assert!(trace.contains("trace_events:send_msg/2"));

    let oracle = read(root.join("crates/dreamvm-sched/tests/trace_oracle.rs"));
    let expected = read(root.join("crates/dreamvm-sched/tests/oracles/trace_oracle.toml"));
    assert!(oracle.contains("fn dream_matches_committed_trace_oracle()"));
    assert!(oracle.contains("\"seq_trace_send_recv\" => run_seq_trace(\"run\")"));
    assert!(expected.contains("otp_version = \"29.0.5\""));
    assert!(expected.contains("name = \"seq_trace_send_recv\""));
    assert!(expected.contains("name = \"seq_trace_term_label\""));

    let seq = read(root.join("crates/dreamvm-sched/tests/cross_sched_seq_trace_reset.rs"));
    assert!(seq.contains("fn tokenless_cross_sched_send_resets_the_sibling_receiver()"));
    assert!(seq.contains("fn active_token_cross_sched_send_installs_on_the_sibling_receiver()"));

    let alias = read(root.join("crates/dreamvm-sched/tests/cross_sched_alias_send.rs"));
    assert!(alias.contains("fn alias_send_from_sibling_reaches_owner_mailbox()"));

    let remote = read(root.join("crates/dreamvm-sched/tests/dist_send_gc_rootset.rs"));
    assert!(remote.contains("fn parked_remote_send_survives_slot_boundary_gc()"));

    let remote_seq =
        read(root.join("crates/dreamvm-cli/tests/dream_seq_trace_dist_send_reset_diff.rs"));
    assert!(remote_seq.contains("fn tokenless_inbound_dist_send_resets_receiver_matching_otp()"));
    assert!(remote_seq.contains("requires mise-pinned OTP 29.0.5"));

    let port = read(root.join("crates/dreamvm-sched/tests/port_bif_wiring.rs"));
    assert!(port.contains("fn send_2_to_port_command_reaches_port_like_bang()"));
    assert!(
        port.contains(
            "fn bang_operator_to_port_malformed_surfaces_badsig_exit_to_trapping_owner()"
        )
    );

    let port_trace = read(root.join("crates/dreamvm-cli/tests/dream_intercept_send_trace_diff.rs"));
    assert!(port_trace.contains("fn an_intercepted_port_send_is_traced_and_ordered_like_otp()"));
    assert!(port_trace.contains("fn a_busy_port_send_traces_once_per_do_send_attempt()"));
}
