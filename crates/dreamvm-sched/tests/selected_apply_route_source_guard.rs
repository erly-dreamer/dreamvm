//! Source guards for selected transient-apply terminals.

#[test]
fn selected_device_results_retain_exact_source_until_destination_publication() {
    let source = include_str!("../src/run_loop/drain.rs");
    let host_drain = source
        .split_once("Drain the [`HostOp`] effect channel under scheduler ownership")
        .expect("the scheduler HostOp drain must remain present")
        .1
        .split_once("Convert pending signals for installed native hosts")
        .expect("the HostOp drain must remain purpose-bounded")
        .0;
    let device_prefix = host_drain
        .find("drive_one_pending_selected_device_apply_result()")
        .expect("the Device FIFO drains one complete ordered prefix");
    let later_cutoff = host_drain
        .find("if self.io.pending_selected_native_apply_fun.is_some()")
        .expect("the later native cutoff remains explicit");
    assert!(device_prefix < later_cutoff);
    assert!(host_drain.contains("SelectedDeviceApplySettlement::Retry) => break 'host_ops"));

    let selected_result = source
        .split_once("Route one selected transient-applier result")
        .expect("selected result route must remain present")
        .1
        .split_once("Deliver a transient applier's outcome")
        .expect("selected result route must precede default delivery")
        .0;
    assert!(selected_result.contains("result: OwnedTerm"));
    assert!(selected_result.contains("SelectedDeviceApplyOutcome::returned(result)"));
    assert!(selected_result.contains("SelectedEncodeRecipe::try_from_borrowed"));
    let role_retirement = selected_result
        .find("let retirement_incident = retire_selected_device_apply_value(roles)")
        .expect("fresh encoder roles retire under containment");
    let panic_retirement = selected_result
        .find("retire_panic_contained(incident)")
        .expect("the independent encoder panic payload retires under containment");
    let incident_terminal = selected_result
        .find("if retirement_incident || encoder_incident")
        .expect("either incident makes the failed attempt terminal");
    assert!(role_retirement < panic_retirement);
    assert!(panic_retirement < incident_terminal);
    assert!(selected_result.contains("publish_selected_device_apply_message"));
    assert!(selected_result.contains("SelectedDeviceApplyPublication::Retry"));
    assert!(selected_result.contains("enqueue_selected_device_apply_retry"));
    assert!(selected_result.contains("apply_result_routes.insert(key, route)"));
    assert!(selected_result.contains("schedule_timer_wake"));
    assert!(!selected_result.contains(".iter().find_map"));

    let owner = include_str!("../src/io.rs");
    let pending = owner
        .split_once("One selected file-device tokenizer result retained")
        .expect("the selected Device route must retain its exact result owner")
        .1
        .split_once("One scheduler-owned operation whose exact continuation")
        .expect("the result owner must remain purpose-bounded")
        .0;
    assert!(pending.contains("result: Option<OwnedTerm>"));
    assert!(pending.contains("impl Drop for SelectedDeviceApplyOutcome"));
    assert!(pending.contains("retire_panic_contained"));

    let routes = owner
        .split_once("Pending apply-result routes")
        .expect("the apply route table must remain documented")
        .1
        .split_once("One-shot senders a native caller deposited")
        .expect("the Device FIFO must remain beside its route table")
        .0;
    assert!(routes.contains("pending_selected_device_apply_head"));
    assert!(routes.contains("pending_selected_device_apply_tail"));
    assert!(owner.contains("pending_next: Option<(u32, u32)>"));

    let selected_exception = source
        .split_once("Route one selected transient-applier exception")
        .expect("selected exception route must remain present")
        .1
        .split_once("fn deliver_selected_fiber_eval_return")
        .expect("selected exception route must precede selected fiber delivery")
        .0;
    assert!(selected_exception.contains("SelectedDeviceApplyOutcome::raised(caught_reason)"));

    let terminal = source
        .split_once("Terminalize one selected apply-result route")
        .expect("selected apply terminal must remain present")
        .1
        .split_once("fn continue_fiber_after_resolver")
        .expect("selected terminal must precede default resolver delivery")
        .0;
    for route in [
        "ApplyResultRoute::Native",
        "ApplyResultRoute::FiberResolver",
        "ApplyResultRoute::FiberEval",
        "ApplyResultRoute::EvalAlias",
        "ApplyResultRoute::ModuleTraceEnabled",
        "ApplyResultRoute::Discard",
    ] {
        assert!(
            terminal.contains(route),
            "missing selected terminal for {route}"
        );
    }
    for forbidden in [
        ".into_term()",
        "deliver_apply_outcome(",
        "deliver_eval_return(",
        "deliver_fiber_eval_return(",
        "deliver_send(",
    ] {
        assert!(
            !terminal.contains(forbidden),
            "selected terminal recovered a forbidden delivery seam: {forbidden}"
        );
    }
}

#[test]
fn selected_device_publication_precedes_wake_and_raw_delivery_is_default_only() {
    let source = include_str!("../src/run_loop/drain.rs");
    let selected = source
        .split_once("Attempt one destination-owned file-device result publication")
        .expect("selected device publication must remain present")
        .1
        .split_once("Deliver a transient applier's outcome")
        .expect("selected publication must precede default apply delivery")
        .0;
    let publish = selected
        .find("publish_selected_device_apply_message")
        .expect("selected device result uses the destination owner transaction");
    let settled = selected[publish..]
        .find("SelectedDeviceApplySettlement::Settled")
        .expect("the route settles only after the publication call")
        + publish;
    assert!(publish < settled);
    assert!(selected.contains("SelectedDeviceApplyPublication::Published"));
    assert!(selected.contains("postcommit_failure"));
    for forbidden in ["ResidentOps::send", "deliver_apply_result(", ".into_term()"] {
        assert!(
            !selected.contains(forbidden),
            "selected Device delivery recovered a raw authority: {forbidden}"
        );
    }

    let default_delivery = source
        .split_once("Build `{'$file_io_apply_result', token, result}`")
        .expect("the classic file-device delivery remains present")
        .1
        .split_once("Apply a [`HostOp::Send`]")
        .expect("the classic delivery remains purpose-bounded")
        .0;
    assert!(default_delivery.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(default_delivery.contains("residents.send(&device_pid, msg)"));
}

#[test]
fn selected_device_lower_transaction_is_recoverable_and_commits_before_wake() {
    let source = include_str!("../src/process_kernel.rs");
    let installer = source
        .split_once("Install one file-device apply-result attempt")
        .expect("the recoverable Device installer must remain present")
        .1
        .split_once("Result of selecting one off-slot resident terminal")
        .expect("the Device installer must remain purpose-bounded")
        .0;
    assert!(installer.contains("prepare_guarded_owned_term_term_build"));
    assert!(installer.contains("PreparationFailure::RootScratchAllocationFailure"));
    assert!(installer.contains("ResidentMailboxPublicationFailure::RootScratchAllocation"));
    assert!(installer.contains("installer.install_recoverable()"));
    assert!(installer.contains("*owned = Some(failure.owned)"));
    assert!(installer.contains("*plan = Some(failure.plan)"));
    assert!(installer.contains("RegionSetFragmentInstallRejection::AllocationFailure"));
    assert!(installer.contains("ResidentMailboxPublicationFailure::HeapInstallAllocation"));
    assert!(installer.contains("SelectedDeviceApplyInstallFailure::Fatal"));

    let selected = source
        .split_once("Publish one selected file-device apply result")
        .expect("the purpose-specific Device transaction must remain present")
        .1
        .split_once("Apply one initiator-side distributed-spawn reply")
        .expect("the Device transaction must remain purpose-bounded")
        .0;

    let wake_preparation = selected
        .find("PreparedOwnedBatch::try_with_capacity(1)")
        .expect("the Device wake is allocation-complete before resident mutation");
    let owner_split = selected
        .find("split_resident_gc_owner")
        .expect("the Device transaction enters the destination owner");
    assert!(wake_preparation < owner_split);
    assert_eq!(
        selected
            .matches("install_selected_device_apply_mailbox_message")
            .count(),
        2,
        "both BEAM and taskless destinations use the recoverable installer"
    );
    assert_eq!(
        selected.matches(".publish_reserved_messages(").count(),
        2,
        "both destination scopes have one mailbox publication terminal"
    );
    let last_publish = selected
        .rfind("publish_reserved_messages")
        .expect("the taskless branch publishes its reserved message");
    let postcommit = selected
        .rfind("finish_selected_lease_disposition")
        .expect("membership settles after both publication branches");
    let wake_commit = selected
        .rfind("commit_prepared_wakeup")
        .expect("the prepared owner wake commits allocation-free");
    assert!(last_publish < postcommit);
    assert!(postcommit < wake_commit);
    assert!(selected.contains("SelectedDeviceApplyPublication::Absent"));
    assert!(selected.contains("SelectedDeviceApplyPublication::Fatal"));
    assert!(selected.contains("SelectedDeviceApplyPublication::Published"));
    assert!(selected.contains("ReservationFailure::Reservation(EpochFailure::Busy)"));
    assert!(selected.contains("SelectedDeviceApplyInstallFailure::Retry"));
    assert!(selected.contains("inject_root_scratch_failure"));
    assert!(!selected.contains("publish_selected_message_owned_build_plan"));
}

#[test]
fn a_closed_native_callback_route_reports_cancelled() {
    let source = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    assert!(source.contains("rx.await.map_err(|_| NativeCallbackError::Cancelled)"));
}
