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
    let lib = include_str!("../src/lib.rs");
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
    let receiver_lost = rust_item(spawn, "fn receiver_lost(&self)");
    let accept_ready = rust_item(spawn, "fn accept_ready(&self)");
    let publication = rust_item(spawn, "fn publish_selected_bound_close(");
    let binding = rust_item(spawn, "fn bind_cleanup(");
    assert!(close.contains("self.publish_selected_bound_close(slot, reason)"));
    assert!(native.contains("self.publish_selected_bound_close("));
    assert!(
        receiver_lost.contains("self.publish_selected_bound_close(slot, ChildCloseReason::Kill)")
    );
    assert!(
        accept_ready.contains("self.publish_selected_bound_close(slot, ChildCloseReason::Kill)")
    );
    let selected_receiver = receiver_lost
        .rsplit_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("receiver loss has one selected branch")
        .1;
    let selected_receiver_bound = selected_receiver
        .split_once("let selected = slot.select_close")
        .expect("receiver loss keeps its unbound terminal after the bound branch")
        .0;
    let selected_ready_failure = accept_ready
        .rsplit_once("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("ready failure has one selected terminal branch")
        .1
        .split_once("slot.cleanup.take()")
        .expect("ready success follows its selected failure terminal")
        .0;
    for (name, selected_branch) in [
        ("receiver loss", selected_receiver_bound),
        ("ready failure", selected_ready_failure),
    ] {
        assert!(selected_branch.contains("self.publish_selected_bound_close("));
        for forbidden in ["cleanup.close", ".select_close(", "drop(slot)"] {
            assert!(
                !selected_branch.contains(forbidden),
                "selected {name} retains split close handoff: {forbidden}"
            );
        }
    }
    assert!(close.contains("cleanup.close_with_reason(reason)"));
    assert!(!native.contains("cleanup.close_with_reason(reason)"));

    let gate = publication
        .find("sender.with_open_raw(|raw|")
        .expect("the selected close holds the shared shutdown gate");
    let take = publication
        .find(".reason\n                        .take()")
        .expect("the selected close takes its exact reason under the gate");
    let pause = publication
        .find("close_enqueue_pause.take()")
        .expect("the race probe pauses at the exact ownership handoff");
    let enqueue = publication
        .find("raw.send(request)")
        .expect("the selected close publishes without reacquiring the gate");
    let unlock = publication
        .find("drop(slot)")
        .expect("the selected close unlocks only after publication");
    let rejection = publication
        .find("settle_disconnected_child_close(reason, ticket)")
        .expect("a disconnected close settles before releasing the gate");
    assert!(
        gate < take && take < pause && pause < enqueue && enqueue < unlock && unlock < rejection,
        "selected close publication and rejection settlement stay one transaction"
    );

    let prebound = binding
        .rfind("let sender = cleanup.sender.clone()")
        .map(|offset| &binding[offset..])
        .expect("the late binding retains its shutdown-fenced sender");
    let prebound_gate = prebound
        .find("sender.with_open_raw(|raw|")
        .expect("late binding holds the shutdown gate");
    let prebound_select = prebound
        .find("slot.select_late_cleanup_close(&cleanup.ticket)")
        .expect("late binding selects its exact close under the gate");
    let prebound_send = prebound
        .find("raw.send(request)")
        .expect("late binding publishes through the raw fenced sender");
    let prebound_unlock = prebound
        .find("drop(slot)")
        .expect("late binding releases the slot after publication");
    assert!(
        prebound_gate < prebound_select
            && prebound_select < prebound_send
            && prebound_send < prebound_unlock,
        "open late binding publishes before releasing the slot"
    );
    let sealed = prebound
        .find("if opened.is_none()")
        .expect("late binding handles a sealed child lane");
    let sealed_branch = &prebound[sealed..];
    let sealed_select = sealed_branch
        .find("slot.select_late_cleanup_close(&cleanup.ticket)")
        .expect("sealed late binding selects its retained close");
    let sealed_settle = sealed_branch
        .find("settle_disconnected_child_close(reason, cleanup.ticket)")
        .expect("sealed late binding settles its exact ticket");
    let sealed_unlock = sealed_branch
        .find("drop(slot)")
        .expect("sealed late binding unlocks after settlement");
    assert!(
        sealed_select < sealed_settle && sealed_settle < sealed_unlock,
        "sealed late binding settles before releasing the slot"
    );

    let sender = rust_item(spawn, "fn with_open_raw<R>(");
    assert!(sender.contains("self.ingress_gate.with_open(|| publish(&self.sender))"));

    let probe_marker = "pub fn test_bound_selected_close_raw_disconnect(";
    let probe_start = spawn
        .find(probe_marker)
        .expect("the executable disconnect probe exposes only value observations");
    let probe_attributes = &spawn[probe_start.saturating_sub(180)..probe_start];
    assert!(probe_attributes.contains(
        "#[cfg(all(feature = \"term-heap-kernel-migration\", feature = \"test-observability\"))]"
    ));
    let probe_signature = &spawn[probe_start
        ..probe_start
            + spawn[probe_start..]
                .find('{')
                .expect("the disconnect probe has a body")];
    assert!(probe_signature.contains(") -> (bool, bool, bool, bool)"));
    for forbidden in [
        "ResidentRuntimeSlot",
        "SelectedIngressGate",
        "ChildRequestSender",
        "StartupCloseTicket",
        "StartupCloseClaim",
        "OwnedTerm",
        "Pid",
    ] {
        assert!(
            !probe_signature.contains(forbidden),
            "the disconnect probe leaks private authority: {forbidden}"
        );
    }
    let probe_export = lib
        .find("pub use spawn_child::test_bound_selected_close_raw_disconnect;")
        .expect("the selected integration composition can call the value-only probe");
    assert!(lib[probe_export.saturating_sub(180)..probe_export].contains(
        "#[cfg(all(feature = \"term-heap-kernel-migration\", feature = \"test-observability\"))]"
    ));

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

#[test]
fn vm_halt_selects_normal_or_retires_an_already_completed_startup() {
    let kernel = include_str!("../src/process_kernel.rs");
    let store = include_str!("../src/resident_store.rs");
    let spawn = include_str!("../src/spawn_child.rs");
    let beam = include_str!("../src/beam.rs");

    let halt = rust_item(kernel, "pub(crate) fn select_resident_halt(");
    let default = halt
        .find("prepared.select_halt(&mut lease)")
        .expect("default halt retains its ordinary normal selector");
    let selected = halt
        .find("lease.retire_completed_startup_terminal()")
        .expect("selected halt first recognizes a completed startup terminal");
    let normal = halt
        .find("OwnedTerm::portable_atom(erly_symbols::Atom::known(\"normal\"))")
        .expect("an open selected startup receives portable normal");
    let owned = halt
        .find("lease.select_owned_startup_terminal(reason)")
        .expect("selected halt consumes the purpose-owned startup reason");
    let raced = halt
        .rfind("lease.retire_completed_startup_terminal()")
        .expect("selected halt accepts a concurrent exact completion");
    assert!(default < selected && selected < normal && normal < owned && owned < raced);
    assert!(!halt.contains("select_owned_replacement_host_exit"));
    assert!(!halt.contains("Atom::known(\"killed\")"));

    let completed = rust_item(store, "pub(crate) fn retire_completed_startup_terminal(");
    assert!(completed.contains("cleanup.terminal_is_completed()"));
    assert!(completed.contains("self.body_mut().startup_cleanup.take()"));
    let exact = rust_item(spawn, "pub(crate) fn terminal_is_completed(&self)");
    assert!(exact.contains("self.ticket.is_completed()"));

    let embedded = rust_item(beam, "impl Drop for Scheduler");
    assert!(embedded.contains("shutdown.retire_selected_ingress()"));
    assert!(embedded.contains("shutdown.halt_resident(&pid)"));
    let standalone = rust_item(kernel, "fn shutdown_residents_contained(&mut self)");
    assert!(standalone.contains("self.retire_selected_shutdown_ingress()"));
    assert!(standalone.contains(".select_resident_halt(&pid)"));
}
