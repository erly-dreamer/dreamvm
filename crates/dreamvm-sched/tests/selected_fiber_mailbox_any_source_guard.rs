//! Structural contract for selected BEAM-fiber receive-any.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn receive_any_selects_the_exact_head_without_a_term_projection() {
    let process = include_str!("../../dreamvm-process/src/resident_ops.rs");
    let selection = between(
        process,
        "pub enum ResidentFiberReceiveSelection<'a> {",
        "/// Why one selected BEAM-fiber candidate",
    );
    assert!(selection.contains("Any,"));
    assert!(selection.contains("Refs(&'a [DreamRef])"));

    let terminal = between(
        process,
        "pub fn prepare_next_exact_resident_fiber_receive(",
        "/// Detach every role required by one selected ordinary send",
    );
    let any = terminal
        .find("ResidentFiberReceiveSelection::Any =>")
        .expect("typed receive-any selector");
    let project = terminal
        .find("self.with_term_ref(payload")
        .expect("reference-selective lexical projection");
    assert!(any < project);
    assert!(terminal.contains("Some((0, ResidentFiberReceiveMatchKind::Other))"));
    assert!(terminal.contains("detach_owned_term_cohort(lease"));
    assert!(terminal.contains("advance_resident_receive_candidate(&candidate)"));
}

#[test]
fn receive_any_reuses_one_complete_inventory_and_move_only_holder() {
    let task = include_str!("../src/task.rs");
    let holder = between(
        task,
        "pub(crate) enum PendingResidentFiberReceive {",
        "/// Scalar receive semantics retained",
    );
    assert!(holder.contains("select_any: bool"));
    assert!(holder.contains("PreparedResidentFiberReceiveRemoval"));
    assert!(holder.contains("PendingFiberReceiveMessage"));
    assert!(!holder.contains("ExecutionWord"));
    assert!(!holder.contains("Term,"));

    let constructors = between(
        task,
        "impl PendingResidentFiberReceive {",
        "/// Contained immutable application message",
    );
    let any = between(
        constructors,
        "pub(crate) fn waiting_any(",
        "pub(crate) fn try_waiting_gen_call(",
    );
    assert!(any.contains("refs: Vec::new()"));
    assert!(any.contains("select_any: true"));

    let inventory = include_str!("../src/root_inventory.rs");
    let terminal = between(
        inventory,
        "pub(crate) fn prepare_next_exact_resident_fiber_receive(",
        "/// Detach one BEAM send source",
    );
    assert!(terminal.contains("RootCountPlan::running(process, interp"));
    assert!(terminal.contains("term_context.prepare_next_exact_resident_fiber_receive("));
    assert!(terminal.contains("drop((interp, zero, table))"));
}

#[test]
fn receive_any_keeps_service_through_trace_and_exact_removal() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drive = between(
        kernel,
        "pub(crate) fn drive_selected_fiber_receive(",
        "/// Build one scalar-only scheduler terminal",
    );
    assert!(drive.contains("ResidentFiberReceiveSelection::Any"));
    assert!(drive.matches("select_any,").count() >= 6);
    let trace = drive
        .find("commit_prepared_resident_signal_delivery(")
        .expect("receive trace publication");
    let removal = drive
        .find("commit_exact_current_fiber_receive_removal(&pid, removal)")
        .expect("exact mailbox removal");
    let ready = drive
        .rfind("PendingResidentFiberReceive::Ready")
        .expect("later-poll resume holder");
    assert!(trace < removal && removal < ready);
    assert!(drive.contains("deadline_abs.is_some_and(|deadline| now_ms >= deadline)"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let wake = between(
        drain,
        "FiberPark::RecvAny { deadline_ms } => {",
        "FiberPark::RecvRefs => {",
    );
    let selected = between(
        wake,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(selected.contains("set_fiber_park(FiberPark::RecvAny"));
    assert!(!selected.contains("take_native_message_with_residents"));

    let ingress = between(
        drain,
        "Desire::MailboxAny { deadline_ms } => {",
        "Desire::MailboxRefs { refs, deadline_ms } => {",
    );
    assert!(ingress.contains("install_selected_fiber_receive_any_wait(pid, deadline)"));
    assert!(ingress.contains("nominate_selected_receive_removal_service(pid, 0)"));
}

#[test]
fn real_scheduler_evidence_pins_message_trace_timeout_and_stale_timer() {
    let evidence = include_str!("fiber_integration.rs");
    for test in [
        "fn fiber_recv_any_resolves_on_message_arrival()",
        "fn in_slot_beam_send_resumes_the_fiber_instead_of_its_bytecode_tail()",
        "fn fiber_recv_any_timeout_is_woken_by_the_timer_wheel()",
        "fn cleared_recv_any_timer_cannot_wake_a_later_park()",
    ] {
        assert!(evidence.contains(test), "missing runtime evidence {test}");
    }
    let receive = between(
        evidence,
        "fn fiber_recv_any_resolves_on_message_arrival()",
        "fn in_slot_beam_send_resumes_the_fiber_instead_of_its_bytecode_tail()",
    );
    assert!(receive.contains("TRACE_RECEIVE"));
    assert!(receive.contains("deliver_routed(&fiber_pid, msg)"));
    assert!(receive.contains("Some(FiberPark::RecvAny { .. })"));
    assert!(receive.contains("== \"receive\""));
}
