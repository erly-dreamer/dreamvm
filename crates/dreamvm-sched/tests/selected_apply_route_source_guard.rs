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
        .split_once("fn continue_selected_fiber_after_resolver")
        .expect("selected terminal must precede resolver delivery")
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
fn selected_native_results_use_one_bounded_fifo_and_off_scheduler_projection() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let host_drain = drain
        .split_once("Drain the [`HostOp`] effect channel under scheduler ownership")
        .expect("the HostOp drain remains present")
        .1
        .split_once("Convert pending signals for installed native hosts")
        .expect("the HostOp drain remains purpose-bounded")
        .0;
    let device = host_drain
        .find("drive_one_pending_selected_device_apply_result")
        .expect("Device results retain first cutoff priority");
    let native = host_drain
        .find("drive_one_pending_selected_native_apply_result")
        .expect("native result continuations drain before later host work");
    let apply_fun = host_drain
        .find("pending_selected_native_apply_fun.is_some()")
        .expect("the later native-fun ingress cutoff remains present");
    assert!(device < native && native < apply_fun);

    let selected_result = drain
        .split_once("Route one selected transient-applier result")
        .expect("selected result routing remains present")
        .1
        .split_once("Route one selected transient-applier exception")
        .expect("return and exception routes remain distinct")
        .0;
    assert!(selected_result.contains("SelectedNativeApplyResultKind::Return"));
    assert!(selected_result.contains("SelectedOwnedEtfEncodeSession::new(result)"));
    assert!(selected_result.contains("enqueue_selected_native_apply_result"));

    let selected_exception = drain
        .split_once("Route one selected transient-applier exception")
        .expect("selected exception routing remains present")
        .1
        .split_once("fn deliver_selected_fiber_eval_return")
        .expect("the exception route remains purpose-bounded")
        .0;
    assert!(selected_exception.contains("SelectedNativeApplyResultKind::CaughtExit"));
    assert!(selected_exception.contains("SelectedOwnedEtfEncodeSession::new(caught_reason)"));
    assert!(
        selected_exception
            .contains("retire_selected_device_apply_value((class, reason, stacktrace))")
    );

    let driver = drain
        .split_once("Advance one bounded selected native-result stage")
        .expect("the bounded native result driver remains present")
        .1
        .split_once("Attempt one destination-owned file-device result publication")
        .expect("the driver remains purpose-bounded")
        .0;
    for required in [
        "SelectedOwnedEtfEncodeProgress::Pending",
        "SelectedOwnedEtfEncodeProgress::NeedCapacity",
        "reserve_work_capacity(required)",
        "NativeCallbackProjectionError::EncodingCapacity(error)",
        "settle_selected_native_apply_encoding_failure",
        "SelectedOwnedEtfEncodeProgress::Ready",
        "NativeCallbackSender::is_closed",
        "reply.send_selected(result)",
        "arm_selected_native_continuation_retry()",
    ] {
        assert!(
            driver.contains(required),
            "missing native result law: {required}"
        );
    }
    assert!(!driver.contains("owned_to_etf"));
    assert!(!driver.contains("into_term()"));
    let reserve = driver
        .find("reserve_work_capacity(required)")
        .expect("the exact requested host capacity is attempted once");
    let rejection = driver[reserve..]
        .find("Err(error) =>")
        .expect("persistent capacity rejection has a terminal branch")
        + reserve;
    let terminal = driver[rejection..]
        .find("settle_selected_native_apply_encoding_failure")
        .expect("capacity rejection settles the exact FIFO head")
        + rejection;
    let advance = driver[terminal..]
        .find("pending_selected_native_apply_result_head = next")
        .expect("terminal capacity rejection advances to the FIFO suffix")
        + terminal;
    assert!(reserve < rejection && rejection < terminal && terminal < advance);
    assert!(drain.contains("selected_native_capacity_failure_settles_head_and_drains_fifo_suffix"));

    assert!(
        selected_result.contains("a duplicate native return restores its linked encoding route")
    );
    assert!(
        selected_exception
            .contains("a duplicate native exception restores its linked encoding route")
    );
    let selected_failure = drain
        .split_once("Terminalize one selected apply-result route")
        .expect("the selected failure terminal remains present")
        .1
        .split_once("fn fail_selected_fiber_eval")
        .expect("the selected failure terminal remains purpose-bounded")
        .0;
    assert!(selected_failure.contains("pending.is_awaiting()"));
    assert!(
        selected_failure
            .contains("generic native route failure is restricted to an unlinked awaiting owner")
    );

    let run_loop = include_str!("../src/run_loop/mod.rs");
    for function in ["pub fn run(&mut self)", "pub fn run_entry("] {
        let outer = run_loop
            .split_once(function)
            .unwrap_or_else(|| panic!("missing outer scheduler drive: {function}"))
            .1;
        let drained = outer
            .split_once("RunResult::Drained =>")
            .expect("the outer drive handles an empty process queue")
            .1;
        let pending = drained
            .find("selected_native_continuation_pending()")
            .expect("selected native continuation work prevents Drained");
        let continuation = &drained[pending..];
        let park = continuation
            .find("park_for_selected_native_continuation()")
            .expect("selected native continuation work yields to its retry deadline");
        let retry = continuation
            .find("continue;")
            .expect("the parked continuation returns to the bounded drive loop");
        assert!(park < retry);
    }

    let owner = include_str!("../src/io.rs");
    assert!(owner.contains("pending_selected_native_apply_result_head"));
    assert!(owner.contains("pending_selected_native_apply_result_tail"));
    assert!(owner.contains("session: dreamvm_etf::SelectedOwnedEtfEncodeSession"));
    assert!(owner.contains("pending_next: Option<(u32, u32)>"));
    assert!(owner.contains("impl Drop for SelectedNativeApplyResult"));

    let callback = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    let raw_send = callback
        .find("pub fn send(self, result: EtfTerm)")
        .expect("the default result sender remains present");
    assert!(
        callback[raw_send.saturating_sub(96)..raw_send]
            .contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
    );
    let reply = callback
        .split_once("enum NativeCallbackReply")
        .expect("the result channel carrier remains private")
        .1
        .split_once("impl NativeCallbackReply")
        .expect("the carrier enum remains purpose-bounded")
        .0;
    assert!(
        reply.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    Term(EtfTerm)")
    );
    let selected_send = callback
        .split_once("pub fn send_selected(")
        .expect("the selected result sender remains present")
        .1
        .split_once("enum NativeCallbackReply")
        .expect("the selected sender remains purpose-bounded")
        .0;
    assert!(!selected_send.contains("EtfTerm"));
    assert!(!selected_send.contains("NativeCallbackReply::Term"));
    let projection = callback
        .split_once("Move-only selected callback result projected")
        .expect("the off-scheduler selected reply remains present")
        .1
        .split_once("Why a native callback could not be dispatched")
        .expect("the selected reply remains purpose-bounded")
        .0;
    let project = projection
        .find("self.project_term()")
        .expect("the receiver projects the complete segmented ETF body");
    let outcome = projection
        .find("self.project_outcome(value)")
        .expect("the complete callback outcome is built before publication");
    let save = projection
        .find("save.publish()")
        .expect("MagicRef recovery publishes only after projection");
    let retire = projection[save..]
        .find("self.retire_source_contained()")
        .expect("the exact source retires after recovery publication");
    assert!(project < outcome && outcome < save && save < retire + save);
    assert!(
        projection
            .contains("std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(source)))")
    );
    assert!(projection.contains("NativeCallbackProjectionError::RetirementIncident"));
    assert!(projection.contains("first_error.or_else"));
    assert!(callback.contains("selected_projection_preserves_the_chronological_first_failure"));
    let projection_panic = projection
        .split_once("Err(incident) => {")
        .expect("a projection panic has an explicit terminal")
        .1
        .split_once("let deferred_magic")
        .expect("projection panic containment precedes deferred saves")
        .0;
    let panic_retirement = projection_panic
        .find("retire_panic_payload_contained(incident)")
        .expect("the projection panic payload retires under containment");
    let source_retirement = projection_panic
        .find("self.retire_source_contained()")
        .expect("the exact selected source retires under containment");
    assert!(panic_retirement < source_retirement);
    assert!(projection.contains("decode_with_prefix"));
    assert!(projection.contains("try_reserve_exact(total_len)"));
    assert!(projection.contains("try_reserve_exact(2)"));
    assert!(projection.contains("NativeCallbackProjectionError::BufferAllocation"));
    assert!(projection.contains("NativeCallbackProjectionError::ProjectionIncident"));
    assert!(!projection.contains("Vec::with_capacity"));
    assert!(!projection.contains("owned_to_etf"));

    let encoding_failure = drain
        .split_once("fn settle_selected_native_apply_encoding_failure")
        .expect("the selected encoding failure terminal remains present")
        .1
        .split_once("fn try_publish_selected_device_apply_route")
        .expect("the selected encoding failure terminal remains purpose-bounded")
        .0;
    assert!(encoding_failure.contains("retire_selected_device_apply_value(source)"));
    assert!(encoding_failure.contains("reply.send_selected_failure(error)"));
    assert!(!encoding_failure.contains("error ="));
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

    let owner_split = selected
        .find("split_resident_gc_owner")
        .expect("the Device transaction enters the destination owner");
    let output_reserve = selected
        .find("output.try_reserve_exact(1)")
        .expect("the Device result reserves its exact output before installation");
    let mailbox_reserve = selected
        .find("reserve_message_insertion(")
        .expect("the Device result reserves its mailbox insertion before installation");
    let install = selected
        .find("install_selected_device_apply_mailbox_message")
        .expect("the Device result installs through its recoverable transaction");
    let publish = selected
        .find("publish_reserved_messages(")
        .expect("the Device result publishes only after complete installation");
    assert!(owner_split < output_reserve);
    assert!(output_reserve < mailbox_reserve);
    assert!(mailbox_reserve < install);
    assert!(install < publish);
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
    assert!(last_publish < postcommit);
    assert!(selected.contains("SelectedDeviceApplyPublication::Absent"));
    assert!(selected.contains("SelectedDeviceApplyPublication::Fatal"));
    assert!(selected.contains("SelectedDeviceApplyPublication::Published"));
    assert!(selected.contains("ReservationFailure::Reservation(EpochFailure::Busy)"));
    assert!(selected.contains("SelectedDeviceApplyInstallFailure::Retry"));
    assert!(selected.contains("inject_root_scratch_failure"));
    assert!(!selected.contains("publish_selected_message_owned_build_plan"));
}

#[test]
fn native_callback_receive_errors_distinguish_close_from_projection() {
    let source = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    assert!(
        source.contains("NativeCallbackReceiveError::Closed => NativeCallbackError::Cancelled")
    );
    assert!(source.contains("NativeCallbackReceiveError::Projection(error) =>"));
    assert!(source.contains("NativeCallbackError::ResultProjection(error)"));
}

#[test]
fn selected_shutdown_discards_shared_autoload_intents_before_retiring_operations() {
    let beam = include_str!("../src/beam.rs");
    let shutdown = beam
        .split_once("impl Drop for Scheduler")
        .expect("scheduler shutdown remains explicit")
        .1
        .split_once("impl Scheduler")
        .expect("scheduler shutdown remains purpose-bounded")
        .0;
    let take = shutdown
        .find("std::mem::take(&mut self.io.module_load_intents)")
        .expect("shutdown claims every scheduler-owned autoload operation");
    let clear = shutdown
        .find("self.io.spawn_module_load_intents.clear()")
        .expect("shutdown clears the scalar spawn-intent index");
    let discard = shutdown
        .find(".discard_intent(intent_id)")
        .expect("shutdown removes each intent from shared coordination");
    let retire = shutdown
        .find("drop(intent)")
        .expect("shutdown retires each private operation after shared discard");
    assert!(take < clear && clear < discard && discard < retire);
    assert!(beam.contains("scheduler_drop_discards_only_its_shared_autoload_intents"));
}
