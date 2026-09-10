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
fn runtime_selected_marker_claims_the_stored_reason_once() {
    let spawn = include_str!("../src/spawn_child.rs");
    let claim = rust_item(spawn, "pub(crate) fn claim_runtime_close(");
    assert!(claim.contains("if !self.claim()"));
    assert!(claim.contains("take_selected_close_reason(self)"));
    assert!(claim.contains("self.complete()"));

    let cleanup = rust_item(spawn, "fn close_selected(self)");
    assert!(cleanup.contains("ChildCloseReason::RuntimeSelected"));
    for forbidden in ["Term::", "OffHeapTerm", "ExecutionWord", "into_raw"] {
        assert!(
            !claim.contains(forbidden) && !cleanup.contains(forbidden),
            "selected close marker exposed {forbidden}"
        );
    }
}
