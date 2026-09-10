//! Source laws for selected startup child-close ownership.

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
fn close_preparation_precedes_directory_retirement() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(process, "pub fn prepare_selected_resident_close<");
    let source_preparation = prepare
        .find("prepare(&self.term_domain_lease, off_vm_count)")
        .expect("the source owners are prepared");
    let directory_claim = prepare
        .find("claim_resident_close(pid, generation)")
        .expect("the exact directory generation retires");
    assert!(source_preparation < directory_claim);
}

#[test]
fn owner_exit_monitor_tag_capacity_precedes_the_close_claim() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = rust_item(process, "pub fn prepare_selected_owner_exit<");
    let monitor_tag_reservation = prepare
        .find("try_reserve_exact(snapshot.selected_monitor_tag_refs.len())")
        .expect("selected monitor-tag capacity is reserved");
    let close_preparation = prepare
        .find("prepare_selected_resident_close(")
        .expect("the exact directory close is prepared");
    assert!(monitor_tag_reservation < close_preparation);

    let close_success = prepare
        .find("let (close, detached) = match prepared_close")
        .expect("the close claim and detached roots return together");
    let handoff = prepare
        .find("handoff(PreparedSelectedOwnerExit")
        .expect("the complete close is handed to the scheduler");
    let claimed_interval = &prepare[close_success..handoff];
    for forbidden in ["try_reserve", ".map_err(", "?;"] {
        assert!(
            !claimed_interval.contains(forbidden),
            "fallible work remains after the close claim: {forbidden}"
        );
    }
}

#[test]
fn startup_reason_and_ticket_survive_the_retry_authority() {
    let kernel = include_str!("../src/process_kernel.rs");
    let selection = rust_item(kernel, "fn select_owned_startup_close_inner(");
    for required in [
        "Some(replacement)",
        "ResidentTerminalStart::Prepared(prepared)",
        "ResidentTerminalStart::Deferred",
        "failure.into_terminal_and_preselection_replacement()",
        "LivePanicOwnerExitPayload::Owned",
        "reason: replacement",
        "park_live_panic_selection",
    ] {
        assert!(
            selection.contains(required),
            "missing retry law: {required}"
        );
    }
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord", "into_raw"] {
        assert!(
            !selection.contains(forbidden),
            "selected startup retry exposed {forbidden}"
        );
    }
}

#[test]
fn claimed_child_close_finishes_before_bootstrap_reaping() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let finish = rust_item(drain, "fn finish_claimed_owner_child_close(");
    let ordinary_start = finish
        .find("select_claimed_startup_close_request")
        .expect("the exact reason enters owner-exit selection");
    let ordinary = &finish[ordinary_start..];
    let terminal = ordinary
        .find("finish_prepared_selected_process_immediately")
        .expect("the prepared close reaches physical retirement");
    let reap = ordinary
        .find("reap_pending_fiber_bootstrap")
        .expect("the stale bootstrap is reaped afterward");
    assert!(terminal < reap);
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord", "into_raw"] {
        assert!(
            !finish.contains(forbidden),
            "selected child close exposed {forbidden}"
        );
    }
}

#[test]
fn runtime_close_request_carries_the_exact_selected_reason_once() {
    let spawn = include_str!("../src/spawn_child.rs");
    let kernel = include_str!("../src/process_kernel.rs");
    let beam_drain = include_str!("../src/run_loop/drain.rs");
    let beam = include_str!("../src/beam.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    for source in [spawn, kernel, beam_drain] {
        assert!(!source.contains("RuntimeSelected"));
        assert!(!source.contains("claim_runtime_close"));
        assert!(!source.contains("close_selected"));
    }

    let close = rust_item(spawn, "fn close_with_reason_claim(");
    let native = rust_item(spawn, "fn close_with_native_source_claim(");
    let binding = rust_item(spawn, "fn bind_cleanup(");
    let prebound = &binding[binding
        .rfind("let reason = match &mut slot.terminal")
        .expect("the late binding recovers its preselected reason")..];
    for (name, function) in [("runtime", close), ("native", native)] {
        let take = function
            .find(".reason\n                    .take()")
            .unwrap_or_else(|| panic!("{name} close takes its selected reason from the slot"));
        let unlock = function[take..]
            .find("drop(slot)")
            .map(|offset| take + offset)
            .unwrap_or_else(|| panic!("{name} close releases the slot mutex"));
        let enqueue = function
            .rfind("cleanup.close_with_reason(reason)")
            .unwrap_or_else(|| panic!("{name} close moves the exact reason into its request"));
        assert!(
            take < unlock && unlock < enqueue,
            "{name} close handoff order"
        );
    }
    let take = prebound
        .find("reason: None")
        .expect("a prebound close leaves no duplicate slot reason");
    let unlock = prebound
        .find("drop(slot)")
        .expect("a prebound close releases the slot mutex");
    let enqueue = prebound
        .find("cleanup.close_with_reason(reason)")
        .expect("a prebound close moves its exact reason into the request");
    assert!(
        take < unlock && unlock < enqueue,
        "prebound close handoff order"
    );

    let request = rust_item(
        spawn,
        "fn close_with_reason(self, reason: ChildCloseReason)",
    );
    assert!(request.contains("SpawnChildRequest::close("));
    assert!(request.contains("settle_disconnected_child_close(reason, ticket)"));

    let drain = rust_item(beam_drain, "pub(super) fn drain_spawn_child_requests(");
    let selected_drain = drain
        .split_once("A selected source close may install")
        .expect("the selected drain documents its cutoff boundary")
        .1;
    assert!(selected_drain.contains("selected_host_op_cutoff_active()"));
    assert!(selected_drain.contains("take_one_spawn_child_request()"));
    assert!(!selected_drain.contains("take_spawn_child_requests()"));
    assert!(selected_drain.contains("SelectedStartupCloseReason::from_owned("));
    assert!(selected_drain.contains("OwnedTerm::portable_atom(Atom::known(\"killed\"))"));

    let native_drain = rust_item(kernel, "fn drain_spawn_requests(&mut self) -> bool");
    assert!(native_drain.contains("selected_host_op_cutoff_active()"));
    assert!(native_drain.contains("take_one_spawn_child_request()"));
    let continuation = rust_item(run_loop, "fn selected_native_continuation_pending(&self)");
    assert!(continuation.contains("self.kernel.selected_host_op_cutoff_active()"));
    let runnable = rust_item(beam, "pub fn has_runnable_work(&self)");
    assert!(runnable.contains("self.kernel.selected_host_op_cutoff_active()"));
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord", "into_raw"] {
        assert!(
            !close.contains(forbidden)
                && !native.contains(forbidden)
                && !request.contains(forbidden),
            "selected close request exposed {forbidden}"
        );
    }
}

#[test]
fn preclosed_claims_cannot_consume_a_reasonless_close_ticket() {
    let spawn = include_str!("../src/spawn_child.rs");
    let owner = rust_item(spawn, "pub(crate) fn claim_close_for_owner(");
    let ready = rust_item(spawn, "fn prepare_ready(");
    let ready_preclosed = ready
        .split_once("let Err(error) = operation()")
        .expect("ready preparation keeps its preclosed branch first")
        .0;

    for (name, function) in [("owner", owner), ("ready", ready_preclosed)] {
        let present = function
            .find("selected.reason.is_some()")
            .unwrap_or_else(|| panic!("{name} checks the exact reason first"));
        let claim = function[present..]
            .find("selected.ticket.claim()")
            .map(|offset| present + offset)
            .unwrap_or_else(|| panic!("{name} then claims the exact ticket"));
        let take = function[claim..]
            .find(".reason\n")
            .map(|offset| claim + offset)
            .unwrap_or_else(|| panic!("{name} finally takes the exact reason"));
        assert!(present < claim && claim < take, "{name} claim ordering");
    }
}
