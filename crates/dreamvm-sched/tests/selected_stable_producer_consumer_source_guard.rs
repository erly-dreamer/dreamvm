//! Source guards for the selected stable-producer consumer.

#[test]
fn selected_staged_delivery_has_one_inventory_owned_terminal() {
    let source = include_str!("../src/process_kernel.rs");
    let consumer = source
        .split_once("Consume the selected stable producer")
        .expect("selected stable-producer consumer must remain present")
        .1
        .split_once("Publish one selected heap-independent value")
        .expect("selected consumer must precede direct publication")
        .0;

    assert!(consumer.contains("prepare_running_resident_inbox"));
    assert!(consumer.contains("install_and_publish_running_resident_inbox"));
    assert!(consumer.contains("contain_failed_resident_staged_front"));
    assert!(consumer.contains("ResidentStagedDrainTransaction::Parked"));
    assert!(consumer.contains("ResidentStagedFrontPreparation::Prepared"));
    assert!(consumer.contains("transaction.take_publication()"));
    assert!(consumer.contains("transaction.restore_retry(entry)"));
    assert!(consumer.contains("transaction.commit()"));
    assert!(consumer.contains("seal_admission_after_source_transit"));
    assert!(!consumer.contains("take_for_preparation"));
    assert!(!consumer.contains("restore_recovered"));
    assert!(!consumer.contains("ResidentStagedDrainTransaction::Retry"));
    assert!(!source.contains("ResidentStagedDrainOutcome::Retry"));
    assert!(!consumer.contains(".inbox.push_signal("));
    assert!(!consumer.contains(".next()"));
    assert!(!consumer.contains("ExitReason::Kill"));
    assert!(!consumer.contains("OffHeapTerm"));
    assert!(source.contains("struct InstalledRunningResidentInboxPublication"));
    assert!(source.contains("impl InstalledRunningResidentInboxPublication"));
    assert_eq!(
        source
            .matches("pub(crate) fn drain_selected_resident_staging(")
            .count(),
        1,
        "selected staging has one production consumer"
    );
    assert!(!source.contains("drain_selected_resident_staging_with_rooted_overlay"));
}

#[test]
fn routed_activation_applies_without_allocating_repost() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let routed = drain
        .split_once("fn apply_routed_pid_signal(")
        .expect("routed PID consumer remains present")
        .1
        .split_once("/// Route or apply a record whose observation was just classified")
        .expect("routed classification precedes application")
        .0;
    let superseded = routed
        .split_once("PidRouteRelation::Superseded { current }")
        .expect("same-epoch activation remains classified")
        .1
        .split_once("PidRouteRelation::NotLive")
        .expect("superseded arm is bounded")
        .0;
    assert!(superseded.contains("route_classified_pid_signal(restamped, false)"));
    assert!(!superseded.contains("repost_routed_pid_signal"));

    let beam = include_str!("../src/beam.rs");
    let scheduler = beam
        .split_once("pub struct Scheduler {")
        .expect("scheduler owner remains present")
        .1
        .split_once("impl Scheduler")
        .expect("scheduler fields precede implementation")
        .0;
    let kernel_at = scheduler
        .find("kernel: ProcessKernel")
        .expect("kernel field");
    let io_at = scheduler
        .find("io: SchedulerIo")
        .expect("receiver owner field");
    assert!(
        kernel_at < io_at,
        "resident close precedes receiver teardown"
    );

    let kernel = include_str!("../src/process_kernel.rs");
    let drop = kernel
        .split_once("impl Drop for ProcessKernel")
        .expect("kernel owns contained resident teardown")
        .1
        .split_once("impl ProcessKernel")
        .expect("drop precedes kernel methods")
        .0;
    assert!(drop.contains("shutdown_residents_contained()"));
}

#[test]
fn selected_owner_exit_is_prepared_before_external_cleanup_and_close() {
    let kernel = include_str!("../src/process_kernel.rs");
    let prepare = kernel
        .split_once("fn prepare_selected_owner_exit_close_on_lease(")
        .expect("the shared withdrawn-lease preparation remains present")
        .1
        .split_once("impl PendingSelectedOwnerExitClaim")
        .expect("the shared preparation precedes pending claims")
        .0;
    assert!(prepare.contains("prepare_selected_owner_exit("));
    assert!(prepare.contains("detach_owned_term_fanout("));
    assert!(prepare.contains("error.into_parts()"));
    assert!(prepare.contains("SelectedResidentTerminalPrepareFailure"));
    assert!(!prepare.contains("finish_prepared_resident_terminal("));
    assert!(kernel.contains("prepare_selected_owner_exit_close_on_lease("));
    assert!(kernel.contains("preselection_status"));

    let finish = kernel
        .split_once("pub(crate) fn finish_prepared_selected_resident_terminal(")
        .expect("selected owner-exit commit remains present")
        .1
        .split_once("pub(crate) fn exit_process(")
        .expect("selected owner-exit commit precedes direct exit")
        .0;
    assert!(finish.contains("commit_selected_owner_exit("));
    assert!(finish.contains("finish_prepared_resident_terminal("));
    assert!(!finish.contains("dreamvm_process::exit_process("));

    let policy = include_str!("../src/run_loop/exit_policy.rs");
    let selected = policy
        .split_once("Prepare, clean, publish, and close one selected owner-exit terminal")
        .expect("selected scheduler exit policy remains present")
        .1
        .split_once("Surface an abnormal exit from OTP's application controller")
        .expect("selected exit policy precedes the legacy application policy")
        .0;
    let prepare_at = selected
        .find("prepare_selected_resident_terminal(selected)")
        .expect("selected exit policy prepares the terminal");
    let cleanup_at = selected
        .find("close_owned_ports_with_reason")
        .expect("selected exit policy performs external cleanup");
    let finish_at = selected
        .find("finish_prepared_selected_resident_terminal")
        .expect("selected exit policy commits the prepared terminal");
    assert!(prepare_at < cleanup_at && cleanup_at < finish_at);
    assert!(selected.contains("park_selected_owner_exit_retry"));
    assert!(selected.contains("drive_due_pending_owner_exit"));
    assert!(selected.contains("schedule_timer_wake"));
    assert!(!selected.contains("owned_signal_reason"));

    let kernel = include_str!("../src/process_kernel.rs");
    let preparation = kernel
        .split_once("pub(crate) fn prepare_selected_resident_terminal(")
        .expect("selected owner-exit preparation remains present")
        .1
        .split_once("pub(crate) fn park_selected_owner_exit_retry(")
        .expect("owner-exit preparation precedes retry parking")
        .0;
    let seal_at = preparation
        .find("seal_running_resident_inbox_admission")
        .expect("owner exit seals the stable producer");
    let fold_at = preparation
        .find("drain_selected_resident_staging")
        .expect("owner exit folds the admitted prefix");
    let park_at = preparation
        .find("park_selected_owner_exit_retry_with_containment")
        .expect("owner exit enters the guarded retry authority after prefix fold");
    assert!(seal_at < fold_at && fold_at < park_at);
    let due = kernel
        .split_once("fn advance_claimed_selected_owner_exit(")
        .expect("the due claim owns selected close preparation")
        .1
        .split_once("fn advance_deferred_owner_exit_override(")
        .expect("selected close preparation precedes deferred replacement")
        .0;
    assert!(due.contains("prepare_selected_owner_exit_close_on_lease("));
    assert!(due.contains("post_close"));
    assert!(due.contains("commit_prepared_selected_owner_exit_lifecycle("));
    assert!(!preparation.contains("SelectedOwnerExitPrepareDisposition::HolderUnavailable"));
    assert!(preparation.contains("ResidentStagedDrainOutcome::Parked"));
    assert!(preparation.contains("SelectedOwnerExitPrepareDisposition::Retry"));

    let beam = include_str!("../src/beam.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    assert!(beam.contains("self.kernel.next_scheduler_deadline()?"));
    assert!(beam.contains("self.kernel.next_scheduler_deadline()"));
    assert!(run_loop.contains("self.kernel.next_scheduler_deadline()"));
    assert!(run_loop.contains("self.drain_pending_selected_owner_exits()"));
}

#[test]
fn selected_startup_and_host_terminals_retain_move_only_owned_roles() {
    let rust_process = include_str!("../../dreamvm-rust-process/src/host.rs");
    assert!(
        rust_process.contains(
            "fn exit_owned(&mut self, reason: dreamvm_term::OwnedTerm) -> ExitDisposition"
        )
    );
    assert!(!rust_process.contains("fn exit_owned(&mut self, reason: OffHeapTerm)"));

    let hosts = include_str!("../src/host_attachment.rs");
    let owned = hosts
        .split_once("fn select_terminal_exit_owned(")
        .expect("selected host exit consumes prepared owned roles")
        .1
        .split_once("Retain a host-owned terminal request without calling its callback")
        .expect("selected host exit precedes terminal-pending publication")
        .0;
    assert!(owned.contains("callback_reason.into_owned()"));
    assert!(owned.contains("attachment_reason.into_owned()"));
    assert!(owned.contains("host.exit_owned(callback_reason.into_owned())"));
    assert!(!owned.contains("term_clone"));
    assert!(!owned.contains("OffHeapTerm"));

    let startup = include_str!("../src/spawn_child.rs");
    assert!(startup.contains("enum SelectedStartupBindingTerminal"));
    assert!(startup.contains("Closing(Option<ChildCloseReason>)"));
    assert!(startup.contains("reason: Option<ChildCloseReason>"));
    assert!(startup.contains("pub(crate) fn take_reason(&mut self)"));
    assert!(startup.contains("self.reason.take()"));

    let store = include_str!("../src/resident_store.rs");
    let deferred_at = store
        .find(
            "deferred_owner_exit: Option<crate::process_kernel::PreparedSelectedResidentTerminal>",
        )
        .expect("the resident retains a deferred selected owner exit");
    let process_at = store[deferred_at..]
        .find("pub(crate) process: Process")
        .expect("the deferred terminal precedes its rooted process owner");
    assert!(process_at > 0);

    let kernel = include_str!("../src/process_kernel.rs");
    let supplemental = kernel
        .split_once("fn select_supplemental_roles(")
        .expect("selected owner exit commits supplemental roles")
        .1
        .split_once("Recoverable selected owner-exit preparation rejection")
        .expect("supplemental role selection has a bounded source region")
        .0;
    assert!(supplemental.contains("select_owned_startup_terminal"));
    assert!(supplemental.contains("select_terminal_exit_owned"));
    assert!(supplemental.contains("ResidentTerminalSelection::Deferred"));
    assert!(!supplemental.contains("term_clone"));
    assert!(!supplemental.contains("OffHeapTerm"));

    let completion = kernel
        .split_once("pub(crate) fn select_hosted_exit_completion(")
        .expect("host completion remains present")
        .1
        .split_once("pub(crate) fn select_supervised_host_task_stopped(")
        .expect("host completion precedes watcher settlement")
        .0;
    assert!(completion.contains("claim_deferred_selected_owner_exit"));
    assert!(completion.contains("ResidentTerminalStart::Prepared(prepared)"));
    assert!(!completion.contains("reason.clone()"));
    assert!(!completion.contains("term_clone"));
}

#[test]
fn selected_host_completion_is_a_rootless_fifo_fence() {
    let substrate = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let host_op = substrate
        .split_once("CompleteHostedExitOwned {")
        .expect("the selected host completion operation remains present")
        .1
        .split_once("SupervisedHostTaskStopped")
        .expect("the completion fence precedes watcher outcomes")
        .0;
    assert!(host_op.contains("pid: Pid"));
    assert!(!host_op.contains("reason:"));
    assert!(
        substrate
            .contains("Self::CompleteHostedExitOwned => HostOp::CompleteHostedExitOwned { pid }")
    );

    let host = include_str!("../../dreamvm-host-runtime/src/gen_server_host.rs");
    assert!(host.contains("Exit(dreamvm_term::OwnedTerm)"));
    let callback = host
        .split_once("fn handle_exit_owned(")
        .expect("the selected Rust host consumes one owned callback role")
        .1
        .split_once("#[cfg(test)]")
        .expect("the callback bridge precedes its unit tests")
        .0;
    assert!(callback.contains("GenServerInboundEvent::Exit(reason)"));
    assert!(!callback.contains("OffHeapTerm::detach"));
    let drive = host
        .split_once("async fn drive<")
        .expect("the hosted task drive remains present")
        .1
        .split_once("The hibernating drive loop")
        .expect("the ordinary drive has a bounded source region")
        .0;
    assert!(drive.contains("dreamvm_etf::owned_to_etf(reason)"));
    assert!(drive.contains("complete_hosted_exit_owned(&mut tx, &pid)"));

    let kernel = include_str!("../src/process_kernel.rs");
    let completion = kernel
        .split_once("pub(crate) fn select_hosted_exit_owned_completion(")
        .expect("the scheduler consumes the rootless completion fence")
        .1
        .split_once("pub(crate) fn select_supervised_host_task_stopped(")
        .expect("owned completion precedes supervised settlement")
        .0;
    assert!(completion.contains("claim_deferred_selected_owner_exit(pid)"));
    assert!(completion.contains("ResidentTerminalStart::Prepared(prepared)"));
    assert!(!completion.contains("event_reason"));
    assert!(!completion.contains("term_clone"));
}

#[test]
fn selected_preparation_validates_every_staged_variant_before_install() {
    let source = include_str!("../../dreamvm-process/src/inbox.rs");
    let preparation = source
        .split_once("prepare_selected_staged_publication")
        .expect("selected staged preparation must remain present")
        .1
        .split_once("prepare_selected_rootless_staged_publication")
        .expect("rooted preparation must precede the native subset")
        .0;

    assert!(preparation.contains("StagedEntry::ResidentMessage"));
    assert!(preparation.contains("ResidentStagedSignal::Recipe"));
    assert!(preparation.contains("ResidentStagedSignal::Identity"));
    assert!(preparation.contains("prevalidate_resident_message_publication"));
    assert!(preparation.contains("prevalidate_resident_signal_publication"));
    let prepared = source
        .split_once("pub enum PrevalidatedResidentStagedPublication")
        .expect("the exact prepared carrier remains present")
        .1
        .split_once("pub enum ResidentStagedPublicationPreparationFailure")
        .expect("the prepared carrier precedes its failure")
        .0;
    assert!(prepared.contains("Message("));
    assert!(prepared.contains("Signal("));
    assert!(prepared.contains("Identity("));
    assert!(source.contains("pub(crate) fn stage_resident_message_batch("));
    assert!(source.contains("pub(crate) fn stage_resident_signal_recipe("));
    assert!(!source.contains("pub fn stage_resident_message_batch("));
    assert!(!source.contains("pub fn stage_resident_signal_recipe("));
}

#[test]
fn selected_owner_exit_keeps_scalar_relationship_order_and_bounded_escalation() {
    let process = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = process
        .split_once("pub fn prepare_selected_owner_exit<DetachError>")
        .expect("selected owner-exit preparation remains present")
        .1
        .split_once("pub fn commit_selected_owner_exit(")
        .expect("selected owner-exit preparation precedes commit")
        .0;
    let scalar_links = prepare
        .rfind("if kind != SelectedOwnerExitReasonKind::Abnormal && trace_parts.is_none()")
        .expect("rootless scalar links remain explicit");
    let scalar_monitors = prepare
        .rfind("if kind != SelectedOwnerExitReasonKind::Abnormal {")
        .expect("scalar monitor publications remain explicit");
    assert!(scalar_links < scalar_monitors);
    assert!(prepare.contains("kind == SelectedOwnerExitReasonKind::SystemLimit"));

    let queued_at = prepare
        .find("prepare_selected_exit_relationships")
        .expect("queued relationships preflight before the snapshot");
    let established_at = prepare
        .find("let mut links")
        .expect("established links remain an explicit snapshot");
    let unlink_projection_at = prepare
        .find("links.retain")
        .expect("queued Unlink is projected out before effective link census");
    let queued_commit_at = prepare
        .find("commit_selected_exit_relationships")
        .expect("queued relationships mutate only after carrier preparation");
    assert!(
        queued_at < established_at
            && established_at < unlink_projection_at
            && unlink_projection_at < queued_commit_at
    );
    assert!(process.contains("enum SelectedOwnerExitPublication"));
    assert!(process.contains("SelectedOwnerExitPublication::Identity"));
    assert!(!process.contains("identity_publications"));
    for role in [
        "SelectedStartupCloseReason",
        "SelectedRustHostCallbackReason",
        "SelectedRustHostAttachmentReason",
    ] {
        assert!(process.contains(role), "selected fanout lost {role}");
    }
    let external = prepare
        .find("destinations.push(SelectedOwnerExitDestination::External)")
        .expect("the external cleanup role remains first");
    let startup = prepare
        .find("destinations.push(SelectedOwnerExitDestination::StartupClose)")
        .expect("the startup role remains named");
    let callback = prepare
        .find("destinations.push(SelectedOwnerExitDestination::RustHostCallback)")
        .expect("the host callback role remains named");
    let attachment = prepare
        .find("destinations.push(SelectedOwnerExitDestination::RustHostAttachment)")
        .expect("the host attachment role remains named");
    let links = prepare
        .find(".map(SelectedOwnerExitDestination::Link)")
        .expect("sorted links retain their fanout role");
    let monitors = prepare
        .find("SelectedOwnerExitDestination::Monitor {")
        .expect("inbound monitors retain their fanout role");
    let distribution = prepare
        .find("destinations.push(SelectedOwnerExitDestination::Distribution)")
        .expect("distribution retains its fanout role");
    let off_vm = prepare
        .find("std::iter::repeat_with(|| SelectedOwnerExitDestination::OffVm)")
        .expect("off-VM callers retain their fanout role");
    assert!(
        external < startup
            && startup < callback
            && callback < attachment
            && attachment < links
            && links < monitors
            && monitors < distribution
            && distribution < off_vm
    );
    assert!(prepare.contains("SelectedOwnerExitSupplementalRoles"));
    let commit = process
        .split_once("pub fn commit_selected_owner_exit(")
        .expect("selected owner-exit commit remains present")
        .1
        .split_once("fn cleanup_prepared_selected_owner_exit_metadata(")
        .expect("selected owner-exit commit precedes cleanup")
        .0;
    assert!(commit.contains("if prepared.lifecycle.is_some()"));
    assert!(commit.contains("return contain_prepared_selected_owner_exit(owner, prepared)"));
    assert!(
        !process.contains("PendingDistUnlinkAck"),
        "the connection-owned UNLINK_ID_ACK must not gain an exit-only duplicate carrier"
    );
}

#[test]
fn guarded_front_and_terminal_holder_settlement_are_event_driven() {
    let process = include_str!("../../dreamvm-process/src/inbox.rs");
    assert!(process.contains("pub struct GuardedResidentStagedFront"));
    assert!(process.contains("seal_admission_and_retire_current_and_suffix"));
    assert!(process.contains("drain.restore_front(entry)"));
    assert!(process.contains("self.staged.restore_front(drain)"));
    assert!(process.contains("std::mem::forget(entry)"));
    assert!(process.contains("std::mem::forget(drain)"));
    assert!(process.contains("self.producer.closed.store(true"));

    let drain = include_str!("../src/run_loop/drain.rs");
    assert!(drain.contains("ResidentStagedDrainOutcome::PendingSpawn"));
    assert!(drain.contains("ResidentStagedDrainOutcome::Parked"));
    assert!(drain.contains("resident_has_staged_ingress(&pid)"));
    assert!(!drain.contains("ResidentStagedDrainOutcome::Retry"));

    let fiber = include_str!("../src/fiber.rs");
    assert!(!fiber.contains("rearm_holder_blocked_owner_exit(pid)"));
    assert!(fiber.contains("if self.kernel.resident_has_staged_ingress(pid)"));
    let kernel = include_str!("../src/process_kernel.rs");
    assert!(
        kernel
            .matches("prepared.reproject_selected_holder(")
            .count()
            >= 3,
        "ordinary, completion, and supervised terminals settle their exact holder"
    );
    assert!(kernel.contains("hosts.take_prepared_terminal(host)"));
    assert!(kernel.contains(".take_exact(&self.pid, self.directory, *key)"));
    assert!(kernel.contains("holder_drop_panic"));
    assert!(!kernel.contains("rearm_holder_blocked_owner_exit"));
    assert_eq!(
        kernel
            .matches("if self.resident_has_staged_ingress(pid)")
            .count(),
        2
    );

    let store = include_str!("../src/resident_store.rs");
    assert!(!store.contains("(deadline != u64::MAX).then_some(deadline)"));
    assert!(store.contains("prevalidate_selected_terminal_holder"));
    assert!(store.contains("commit_selected_terminal_holder_reprojection"));
    assert!(!store.contains("rearm_holder_blocked_owner_exit"));
    let claim = kernel
        .split_once("pub(crate) fn claim_due_pending_owner_exit(")
        .expect("the bounded owner-exit retry driver remains present")
        .1
        .split_once("pub(crate) fn finish_prepared_selected_resident_terminal(")
        .expect("the retry driver precedes the close terminal")
        .0;
    assert!(!claim.contains("if deadline == u64::MAX"));
    assert!(kernel.contains("fn due_pending_owner_exit_pid("));
    assert!(kernel.contains("residents.rotate_pending_owner_exit_front()"));
}

#[test]
fn selected_owner_down_hook_cannot_overtake_physical_close() {
    let kernel = include_str!("../src/process_kernel.rs");
    let contained = kernel
        .split_once("pub(crate) fn finish_contained_prepared_selected_resident_terminal(")
        .expect("contained selected close remains present")
        .1
        .split_once("pub(crate) fn finish_prepared_selected_resident_terminal(")
        .expect("contained close precedes ordinary close")
        .0;
    let ordinary = kernel
        .split_once("pub(crate) fn finish_prepared_selected_resident_terminal(")
        .expect("ordinary selected close remains present")
        .1
        .split_once("pub(crate) fn exit_process(")
        .expect("ordinary close precedes direct exit")
        .0;

    for (tail, relationship) in [
        (contained, "contain_prepared_selected_owner_exit"),
        (ordinary, "commit_selected_owner_exit"),
    ] {
        let catch_at = tail
            .find("let owner_down = std::panic::catch_unwind")
            .expect("owner-down hooks are contained");
        let hook_at = tail
            .find("resource_owner_registry.fire_owner_down(&pid)")
            .expect("owner-down still fires exactly once");
        let relationship_at = tail
            .find(relationship)
            .expect("relationship retirement remains present");
        let close_at = tail
            .find("finish_prepared_resident_terminal(")
            .expect("physical close remains present");
        let replay_at = tail
            .find("std::panic::resume_unwind(payload)")
            .expect("the earliest incident is replayed");
        assert!(
            catch_at < hook_at
                && hook_at < relationship_at
                && relationship_at < close_at
                && close_at < replay_at
        );
    }
}

#[test]
fn active_beam_exit_enters_the_guarded_owner_exit_claim() {
    let kernel = include_str!("../src/process_kernel.rs");
    let active = kernel
        .split_once("fn drain_current_selected_staging(")
        .expect("the active BEAM prefix fold remains present")
        .1
        .split_once("pub(crate) fn detach_running_owned_term(")
        .expect("the prefix fold precedes ordinary detach helpers")
        .0;
    assert!(active.contains("begin_guarded_resident_drain"));
    assert!(active.contains("RootCountPlan::running"));
    assert!(active.contains("RunningRootInventory::new"));
    assert!(active.contains("install_and_publish_running_resident_inbox"));

    let drive = kernel
        .split_once("pub(crate) fn drive_next_beam<R>(")
        .expect("the outer BEAM lease driver remains present")
        .1
        .split_once("pub(crate) fn resume_beam_after_autoload(")
        .expect("the BEAM driver has a bounded source region")
        .0;
    assert!(drive.contains("park_selected_owner_exit_on_lease("));
    assert!(drive.contains("owner_exit_retry_delay_ms: Some(0)"));
    assert!(drive.contains("residents.queue_wakeup(pid)"));
    assert!(!drive.contains("prepare_selected_owner_exit_on_lease_owned("));

    let store = include_str!("../src/resident_store.rs");
    let startup = include_str!("../src/spawn_child.rs");
    assert!(store.contains("select_ready_startup_terminal"));
    assert!(startup.contains("select_ready_runtime_terminal"));
    assert!(startup.contains("exact_cleanup_terminal_is_ready"));
    assert!(!active.contains("reason.clone()"));
}

#[test]
fn selected_fiber_exit_uses_the_beam_trap_terminal_only() {
    let manifest = include_str!("../Cargo.toml");
    let selected = manifest
        .split_once("term-heap-kernel-migration = [")
        .expect("the selected scheduler feature remains declared")
        .1
        .split_once(']')
        .expect("the selected scheduler feature remains bounded")
        .0;
    assert!(
        selected.contains("\"beam\","),
        "the selected scheduler topology must include the BEAM owner"
    );

    let kernel = include_str!("../src/process_kernel.rs");
    assert!(
        kernel.contains("#[cfg(not(feature = \"beam\"))]\n    fn drive_fibers(&mut self) -> bool")
    );
    assert!(
        kernel.contains("#[cfg(not(feature = \"beam\"))]\n    fn poll_fiber_under_exact_lease(")
    );
    assert!(kernel.contains(
        "#[cfg(not(feature = \"beam\"))]\n    #[test]\n    fn native_fiber_multi_call_reports_remote_pid_as_unroutable()"
    ));
    assert!(kernel.contains(
        "#[cfg(not(feature = \"beam\"))]\n    #[test]\n    fn native_fiber_reports_signal_delivery_as_unavailable()"
    ));
    let run_one = kernel
        .split_once("pub fn run_one(&mut self) -> RunResult")
        .expect("the native process driver remains present")
        .1
        .split_once("pub fn set_max_message_queue_len")
        .expect("the native process driver remains bounded")
        .0;
    assert!(run_one.contains(
        "#[cfg(not(feature = \"beam\"))]\n        {\n            progressed |= self.drive_fibers();"
    ));

    let drain = include_str!("../src/run_loop/drain.rs");
    let fiber = drain
        .split_once("fn poll_fiber_trap(&mut self, pid: &DreamPid)")
        .expect("the BEAM fiber trap poller remains present")
        .1
        .split_once("fn resolve_ready_trap(")
        .expect("the BEAM fiber poller precedes trap settlement")
        .0;
    assert!(fiber.contains("self.resolve_ready_trap("));
    assert!(kernel.contains("prepared_terminal: Option<PreparedSelectedResidentTerminal>"));
}

#[test]
fn selected_process_root_schema_maps_every_exact_role() {
    let roots = include_str!("../src/root_inventory.rs");
    for role in [
        "ActiveSeqTraceLabel",
        "InboxMessage",
        "InboxSeqTraceLabel",
        "InboxSignalExitReason",
        "InboxSignalSeqTraceLabel",
        "InboxSignalDownReason",
        "InboxSignalSystemTaskRequestId",
        "InboxSignalAliasMessage",
        "InboxSignalAliasSeqTraceLabel",
        "DeferredMessage",
        "PendingProcessDictionaryKey",
        "PendingProcessDictionaryValue",
        "IoOption",
    ] {
        assert!(
            roots.contains(&format!("ProcessExecutionRootKind::{role}")),
            "selected root schema lost {role}"
        );
        assert!(
            roots.contains(&format!("RootCategory::{role}")),
            "selected root category lost {role}"
        );
    }
    let visitor = roots
        .split_once("fn visit_process<'roots>(\n    process: ProcessRootScope<'roots>,\n    sink:")
        .expect("the selected process visitor remains present")
        .1
        .split_once("#[cfg(all(test")
        .expect("the selected process visitor precedes tests")
        .0;
    assert!(visitor.contains("sink.root(category, slot)"));
    assert!(!visitor.contains("match kind {}"));
}
