//! Source laws for selected process-introspection transport and service.

fn declaration_body<'source>(source: &'source str, declaration: &str) -> &'source str {
    let start = source
        .find(declaration)
        .unwrap_or_else(|| panic!("missing declaration: {declaration}"));
    let body_start = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("declaration body must open");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[body_start..].iter().enumerate() {
        match *byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..body_start + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration body must close: {declaration}")
}

#[test]
fn selected_process_info_uses_one_lexical_effect_and_caller_ingress_reply() {
    let bif = include_str!("../../dreamvm-bif-erlang/src/process.rs");
    let request = declaration_body(bif, "fn selected_process_info_request(");
    assert!(request.contains("args.with_term_ref(1"));
    assert!(request.contains("visit_list(usize::MAX"));
    assert!(!request.contains("OffHeapTerm"));
    assert!(!request.contains("Term::"));

    for declaration in [
        "fn bif_process_info_selected<'call>(",
        "fn bif_process_info_1_selected<'call>(",
    ] {
        let body = declaration_body(bif, declaration);
        assert!(body.contains("process.select_introspection("));
        assert!(body.contains("selected_process_info_trap(wait)"));
        assert!(!body.contains("push_pending_introspect"));
        assert!(!body.contains("try_route_cross_sched"));
    }

    let process_bif = include_str!("../../dreamvm-process/src/process_bif.rs");
    let effect = declaration_body(process_bif, "pub enum SelectedProcessBifEffect");
    assert!(effect.contains("Introspection"));
    assert!(effect.contains("SelectedIntrospectRequest"));
    assert!(effect.contains("ResidentIntrospectReplyAck"));
    let select = declaration_body(process_bif, "pub fn select_introspection(");
    assert!(select.contains("ResidentIntrospectReplyAck::channel()"));
    assert!(select.contains("SelectedProcessBifEffect::Introspection"));
    assert!(!select.contains("queue_wakeup"));
    assert!(!select.contains("push_pending_introspect"));
}

#[test]
fn selected_admission_reserves_before_consuming_and_keeps_observed_status() {
    let process = include_str!("../../dreamvm-process/src/process.rs");
    let pending = declaration_body(process, "pub struct PendingIntrospect");
    assert!(pending.contains("pub observed_status: Option<ProcessStatus>"));

    let status = declaration_body(
        process,
        "pub fn prepare_selected_introspect_admission_status(",
    );
    assert!(status.contains("let status = self.status.clone()"));
    assert!(status.contains("selected_introspect_admission_status = Some(status)"));
    let reserve = declaration_body(process, "pub fn try_reserve_selected_pending_introspect(");
    assert!(reserve.contains("pending_introspect_mut().try_reserve(1)"));
    let commit = declaration_body(process, "pub fn commit_next_selected_introspect_request(");
    let take_status_at = commit
        .find("selected_introspect_admission_status")
        .expect("commit takes its saved status");
    let take_request_at = commit
        .find("take_next_selected_introspect_request")
        .expect("commit consumes its exact request");
    let publish_at = commit
        .find("request.observed_status.get_or_insert(observed_status)")
        .expect("commit fills a missing request-position status");
    assert!(take_status_at < take_request_at && take_request_at < publish_at);

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let admit = declaration_body(table, "pub fn admit_next_selected_introspect(");
    let status_at = admit
        .find("prepare_selected_introspect_admission_status")
        .expect("admission snapshots status");
    let index_at = admit
        .find("prepare_publish")
        .expect("admission reserves its pending index");
    let holder_at = admit
        .find("try_reserve_selected_pending_introspect")
        .expect("admission reserves its pending holder");
    let commit_at = admit
        .find("commit_next_selected_introspect_request")
        .expect("admission commits its signal");
    let index_commit_at = admit
        .find("commit_prepared")
        .expect("admission publishes its pending index");
    assert!(status_at < index_at);
    assert!(index_at < holder_at && holder_at < commit_at && commit_at < index_commit_at);
}

#[test]
fn selected_self_status_override_survives_transport_and_request_cutoff() {
    let process_bif = include_str!("../../dreamvm-process/src/process_bif.rs");
    let effect = declaration_body(process_bif, "pub enum SelectedProcessBifEffect");
    assert!(effect.contains("observe_self_as_running: bool"));
    let select = declaration_body(process_bif, "pub fn select_introspection(");
    let detect_at = select
        .find("let observe_self_as_running = target == requester")
        .expect("self introspection records its lexical running override");
    let effect_at = select[detect_at..]
        .find("SelectedProcessBifEffect::Introspection")
        .map(|offset| detect_at + offset)
        .expect("self introspection publishes its effect");
    let preserve_at = select[effect_at..]
        .find("observe_self_as_running,")
        .map(|offset| effect_at + offset)
        .expect("the effect preserves its self-status override");
    assert!(detect_at < effect_at && effect_at < preserve_at);

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let prepare = declaration_body(table, "pub fn prepare_introspect_request(");
    assert!(prepare.contains("observe_self_as_running: bool"));
    assert!(prepare.contains("Signal::IntrospectRequest"));
    assert!(prepare.contains("observe_self_as_running,"));

    let signal_queue = include_str!("../../dreamvm-process/src/signal_queue.rs");
    let signal = declaration_body(signal_queue, "pub enum Signal");
    assert!(signal.contains("IntrospectRequest"));
    assert!(signal.contains("observe_self_as_running: bool"));

    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let staged = declaration_body(inbox, "enum StagedSignalKind");
    assert!(staged.contains("IntrospectRequest"));
    assert!(staged.contains("observe_self_as_running: bool"));
    for declaration in [
        "pub fn into_resident_signal(self) -> ResidentStagedSignal",
        "fn from_identity_signal(signal: Signal) -> Self",
    ] {
        let body = declaration_body(inbox, declaration);
        assert!(body.contains("Signal::IntrospectRequest"));
        assert!(body.matches("observe_self_as_running").count() >= 2);
    }

    let take = declaration_body(inbox, "pub fn take_next_selected_introspect_request(");
    assert!(take.contains("observe_self_as_running"));
    assert!(take.contains(
        "observed_status: observe_self_as_running.then_some(crate::ProcessStatus::Running)"
    ));

    let process = include_str!("../../dreamvm-process/src/process.rs");
    let commit = declaration_body(process, "pub fn commit_next_selected_introspect_request(");
    assert!(commit.contains("request.observed_status.get_or_insert(observed_status)"));
    assert!(!commit.contains("request.observed_status = Some(observed_status)"));
}

#[test]
fn selected_source_import_plans_precede_holder_arming() {
    let kernel = include_str!("../src/process_kernel.rs");
    let running = declaration_body(kernel, "fn import_running_selected_introspect_source(");
    let running_plan_at = running
        .find("let plan = PreparedTermBuildPlan::build")
        .expect("running import prepares its build plan");
    let running_holder_at = running
        .find("begin_resident_introspect_source")
        .expect("running import arms its interpreter holder");
    assert!(running_plan_at < running_holder_at);

    for (declaration, holder) in [
        (
            "pub(crate) fn complete_taskless_selected_introspect(",
            "begin_selected_taskless_introspect_source",
        ),
        (
            "pub(crate) fn complete_parked_selected_introspect(",
            "begin_resident_introspect_source",
        ),
    ] {
        let body = declaration_body(kernel, declaration);
        let plan_at = body
            .find("let import_plan = PreparedTermBuildPlan::build")
            .unwrap_or_else(|| panic!("{declaration} prepares its import plan"));
        let holder_at = body
            .find(holder)
            .unwrap_or_else(|| panic!("{declaration} arms its import holder"));
        assert!(
            plan_at < holder_at,
            "{declaration} must finish fallible plan preparation before holder arming"
        );
    }
}

#[test]
fn selected_parse_and_snapshot_keep_every_request_role_owner_joined() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");

    let parse = declaration_body(interp, "pub fn parse_selected_introspect_request(");
    assert!(parse.contains("with_resident_introspect_source"));
    assert!(parse.contains("source.visit_list(usize::MAX"));
    assert!(parse.contains("|source| source.pin()"));
    assert!(parse.contains("ResidentStatelessBifFailure::TerminalInstall"));
    assert!(!parse.contains("??"));
    assert!(!parse.contains("OffHeapTerm"));
    assert!(!parse.contains("Term::"));

    let snapshot = declaration_body(interp, "pub fn selected_introspect_execution_snapshot(");
    assert!(snapshot.contains(".map(ExecutionModuleOwner::dispatch_borrow)"));
    assert!(snapshot.contains("ResidentStatelessBifFailure::StaleRequest"));
    assert!(!snapshot.contains("self.cur_module"));
    assert!(snapshot.contains("with_pinned_term_ref_pair"));
    assert!(snapshot.contains("equivalent_equal(&candidate)"));
    assert!(snapshot.contains(".with_term_ref(*key, |key| key.pin())"));
    assert!(snapshot.contains(".with_term_ref(*value, |value| value.pin())"));
    assert!(!snapshot.contains("ProcessTermScope::pin_term_ref"));
    assert!(!snapshot.contains("??"));
}

#[test]
fn taskless_and_parked_success_settle_after_the_consuming_restore_attempt() {
    let kernel = include_str!("../src/process_kernel.rs");
    for declaration in [
        "pub(crate) fn complete_taskless_selected_introspect(",
        "pub(crate) fn complete_parked_selected_introspect(",
    ] {
        let body = declaration_body(kernel, declaration);
        let restore_at = body
            .find("let restored = lease.restore_origin();")
            .unwrap_or_else(|| panic!("{declaration} attempts its consuming restore"));
        let completion_at = body
            .find("let completion = match transaction")
            .unwrap_or_else(|| panic!("{declaration} preserves its successful transaction"));
        let successful_at = body
            .find(
                "Ok(Some((reply, source))) => Some(SelectedIntrospectCompletion::new(reply, source))",
            )
            .unwrap_or_else(|| panic!("{declaration} preserves reply and source together"));
        let owner_at = body
            .find("self.with_resident_owner(|owner|")
            .unwrap_or_else(|| panic!("{declaration} enters the exact resident owner scope"));
        let settle_at = body
            .find("commit_selected_introspect_completion(owner, completion)")
            .unwrap_or_else(|| panic!("{declaration} settles every successful completion"));
        assert!(restore_at < completion_at);
        assert!(completion_at < successful_at && successful_at < owner_at);
        assert!(owner_at < settle_at);
        assert!(
            !body.contains("lease.restore_origin()?"),
            "{declaration} must not abandon a successful completion on restore failure"
        );

        let contained_at = body
            .find("(_, Err(incident)) => Err(SelectedIntrospectTargetBuildFailure::Contained(incident))")
            .unwrap_or_else(|| panic!("{declaration} reports a settlement incident"));
        let fatal_at = body
            .find("(Err(_), Ok(_)) => Err(SelectedIntrospectTargetBuildFailure::Fatal)")
            .unwrap_or_else(|| panic!("{declaration} reports a clean restore failure as fatal"));
        assert!(settle_at < contained_at && contained_at < fatal_at);
    }
}

#[test]
fn arrival_claim_stops_after_the_committed_request_front() {
    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let front = declaration_body(
        inbox,
        "pub fn is_selected_introspect_request(&self) -> bool",
    );
    assert!(front.contains("StagedSignalKind::IntrospectRequest"));
    let drain_drop = declaration_body(inbox, "impl Drop for GuardedResidentStagedDrain {");
    for terminal in [
        "state.closed = true",
        "state.batch.take()",
        "state.queue.drain()",
        "state.observed = state.accepted",
        "state.wake = ArrivalWakeState::Terminal(generation)",
    ] {
        assert!(
            drain_drop.contains(terminal),
            "arrival-drain unwind lost terminal conservation: {terminal}"
        );
    }

    let kernel = include_str!("../src/process_kernel.rs");
    let drain = declaration_body(kernel, "pub(crate) fn drain_selected_resident_staging(");
    let match_marker = "let transaction = match kind {";
    let outer_match = drain
        .find(match_marker)
        .expect("the staging consumer selects its resident kind");
    let inner_match_at = drain[outer_match + match_marker.len()..]
        .find(match_marker)
        .map(|offset| outer_match + match_marker.len() + offset)
        .expect("the rooted consumer has one inner execution-kind transaction");
    let rooted_match = declaration_body(&drain[inner_match_at..], match_marker);
    let beam_at = rooted_match
        .find("ResidentExecutionKind::Beam => lease")
        .expect("the BEAM consumer remains explicit");
    let taskless_at = rooted_match
        .find("ResidentExecutionKind::Taskless => {")
        .expect("the taskless consumer remains explicit");
    let terminal_at = rooted_match[taskless_at..]
        .find("ResidentExecutionKind::Fiber")
        .map(|offset| taskless_at + offset)
        .expect("the unreachable native variants bound the rooted transaction");
    let beam = &rooted_match[beam_at..taskless_at];
    let taskless = &rooted_match[taskless_at..terminal_at];
    for (label, consumer) in [("BEAM", beam), ("taskless", taskless)] {
        let claim = consumer
            .find("drain.claim_front()")
            .unwrap_or_else(|| panic!("{label} claims the exact FIFO front"));
        let boundary = consumer
            .find("let introspect_boundary = front")
            .unwrap_or_else(|| panic!("{label} records the introspection boundary"));
        let prepare = consumer
            .find("prepare_running_resident_inbox")
            .unwrap_or_else(|| panic!("{label} prepares the claimed front"));
        let publish = consumer
            .find("prepare_scheduler_resident_inbox_postcommit")
            .unwrap_or_else(|| panic!("{label} publishes the prepared front"));
        assert!(consumer.contains("front.restore_and_take_owner_claim()"));
        assert!(consumer.contains("transaction.restore_and_take_owner_claim()"));
        let commit = consumer
            .find("transaction.commit_and_take_owner_claim()")
            .unwrap_or_else(|| panic!("{label} commits and retains the arrival owner"));
        let restore = commit
            + consumer[commit..]
                .find("restore_arrival_owner_claim(owner)")
                .unwrap_or_else(|| panic!("{label} restores the arrival owner after commit"));
        let stop = consumer
            .find("introspect_boundary")
            .and_then(|first| {
                consumer[first + "introspect_boundary".len()..]
                    .find("ResidentStagedDrainTransaction::IntrospectBoundary")
                    .map(|offset| first + "introspect_boundary".len() + offset)
            })
            .unwrap_or_else(|| panic!("{label} stops at the committed request boundary"));
        assert!(claim < boundary && boundary < prepare);
        assert!(prepare < publish && publish < commit && commit < restore && restore < stop);
    }
    for forbidden in [
        "remaining_direct_kills",
        "remaining_direct_kill",
        "scan_direct_kill",
        "direct_kill_suffix",
    ] {
        assert!(
            !drain.contains(forbidden),
            "selected cutoff must not scan the untouched suffix: {forbidden}"
        );
    }
    let after_rooted_match = &drain[inner_match_at + rooted_match.len()..];
    let native_at = after_rooted_match
        .find("ResidentExecutionKind::Fiber | ResidentExecutionKind::RustHost =>")
        .expect("the native transaction follows rooted settlement");
    let rooted_settlement = &after_rooted_match[..native_at];
    let finish = rooted_settlement
        .find("finish_selected_staged_action_lease")
        .expect("the rooted staged-action lease has one common settlement tail");
    let return_transaction = rooted_settlement[finish..]
        .find("transaction")
        .map(|offset| finish + offset)
        .expect("the settled transaction determines the drain outcome");
    assert!(finish < return_transaction);
}

#[test]
fn all_selected_holder_paths_share_the_service_boundary_and_status_snapshot() {
    let error = include_str!("../../dreamvm-interp/src/lib.rs");
    assert!(error.contains("ResidentIntrospectAdmissionFailed"));
    assert!(error.contains("ResidentIntrospectServiceBoundary"));

    let kernel = include_str!("../src/process_kernel.rs");
    for declaration in [
        "pub(crate) fn complete_running_selected_introspect(",
        "pub(crate) fn complete_taskless_selected_introspect(",
        "pub(crate) fn complete_parked_selected_introspect(",
    ] {
        let body = declaration_body(kernel, declaration);
        assert!(body.contains("observed_status"));
        assert!(body.contains("selected_process_info_snapshot_at"));
    }

    let run_loop = include_str!("../src/run_loop/mod.rs");
    assert!(run_loop.contains("pending_selected_introspect_observed_status()"));
    assert!(run_loop.contains("complete_running_selected_introspect(task, &mut heap_scope)"));
    assert!(run_loop.contains("ProcessStatus::Waiting"));
}

#[test]
fn source_retirement_is_contained_and_owner_exit_attempts_every_reply() {
    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let split = declaration_body(inbox, "pub fn into_reply_and_source(");
    assert!(split.contains("SelectedIntrospectSourceRetirement"));
    let retire = declaration_body(inbox, "pub fn retire(self) -> std::thread::Result<()>");
    assert!(retire.contains("catch_unwind"));
    assert!(retire.contains("drop(self.items)"));

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let lifecycle = declaration_body(
        table,
        "pub fn commit_prepared_selected_owner_exit_lifecycle(",
    );
    assert!(lifecycle.contains("commit_selected_exit_introspect"));
    assert!(lifecycle.contains("for retired in introspect_retirements.drain(..)"));
    assert!(lifecycle.contains("introspect_failures.push(reply)"));
    let exit = declaration_body(table, "pub fn commit_selected_owner_exit(");
    assert!(exit.contains("for failure in introspect_failures"));
    assert!(exit.contains("retain_first_selected_incident"));

    let kernel = include_str!("../src/process_kernel.rs");
    let retired = declaration_body(kernel, "fn commit_retired_introspect_request(");
    assert!(retired.contains("retired.into_parts()"));
    assert!(retired.contains("commit_prepared_resident_signal_delivery"));
    assert!(retired.contains("retain_first_panic"));
}

#[test]
fn selected_check_process_code_remains_a_system_task() {
    let bif = include_str!("../../dreamvm-bif-erlang/src/process.rs");
    let system_task = declaration_body(bif, "fn selected_system_task_kind(");
    assert!(system_task.contains("\"check_process_code\""));
    assert!(system_task.contains("SystemTaskKind::CheckProcessCode"));

    let selected_atom = declaration_body(bif, "fn selected_process_info_atom_request(");
    let selected_request = declaration_body(bif, "fn selected_process_info_request(");
    assert!(!selected_atom.contains("CheckProcessCode"));
    assert!(!selected_request.contains("CheckProcessCode"));

    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let items = declaration_body(resources, "pub enum IntrospectItems");
    assert!(items.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));
    assert!(items.contains("CheckProcessCode(OffHeapTerm)"));

    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let intercept_call = "self.try_intercept_check_process_code(";
    let call_at = interp
        .find(intercept_call)
        .expect("legacy CPC intercept remains available under default cfg");
    let cfg_at = interp[..call_at]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy CPC call retains its default-only cfg");
    assert!(call_at - cfg_at < 256);

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let selected_admit = declaration_body(table, "pub fn admit_next_selected_introspect(");
    assert!(!selected_admit.contains("push_pending_introspect"));
    let kernel = include_str!("../src/process_kernel.rs");
    for declaration in [
        "pub(crate) fn drain_selected_resident_staging(",
        "pub(crate) fn complete_running_selected_introspect(",
        "pub(crate) fn complete_taskless_selected_introspect(",
        "pub(crate) fn complete_parked_selected_introspect(",
    ] {
        assert!(!declaration_body(kernel, declaration).contains("push_pending_introspect"));
    }
}

#[test]
fn raw_introspection_requests_and_code_checks_are_default_only() {
    let resources = include_str!("../../dreamvm-resources/src/cross_sched.rs");
    let signals = declaration_body(resources, "pub enum CrossSchedSignal");
    for variant in ["IntrospectRequest {", "CheckProcessCode {"] {
        let variant_at = signals
            .find(variant)
            .unwrap_or_else(|| panic!("raw legacy variant remains visible: {variant}"));
        let cfg_at = signals[..variant_at]
            .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
            .unwrap_or_else(|| panic!("raw legacy variant lacks default-only cfg: {variant}"));
        assert!(variant_at - cfg_at < 128, "stale cfg before {variant}");
    }

    let drain = include_str!("../src/run_loop/drain.rs");
    let apply = declaration_body(drain, "fn apply_local_cross_sched_signal(");
    for arm in [
        "CrossSchedSignal::IntrospectRequest {",
        "CrossSchedSignal::CheckProcessCode {",
    ] {
        let arm_at = apply
            .find(arm)
            .unwrap_or_else(|| panic!("legacy raw drain arm remains visible: {arm}"));
        let cfg_at = apply[..arm_at]
            .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
            .unwrap_or_else(|| panic!("legacy raw drain arm lacks default-only cfg: {arm}"));
        assert!(arm_at - cfg_at < 128, "stale cfg before {arm}");
    }

    let pid_route = include_str!("../../dreamvm-process/src/pid_route.rs");
    let target = declaration_body(pid_route, "fn pid_target(");
    let request_at = target
        .find("CrossSchedSignal::IntrospectRequest")
        .expect("legacy raw request remains routed for default builds");
    let cfg_at = target[..request_at]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy raw routing retains its default-only cfg");
    assert!(request_at - cfg_at < 128);
    assert!(target.contains("| CrossSchedSignal::CheckProcessCode"));
}

#[test]
fn legacy_introspection_builders_and_reply_cell_are_default_only() {
    let routing = include_str!("../src/routing.rs");
    assert!(!routing.contains(
        "Channel, CrossSchedSignal, IntrospectItems, IntrospectReply, MigrationOverride"
    ));
    let reply_export = routing
        .find("pub use dreamvm_resources::cross_sched::IntrospectReply;")
        .expect("the default scheduler facade retains its legacy reply cell");
    let reply_cfg = routing[..reply_export]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("the legacy reply-cell export is default-only");
    assert!(reply_export - reply_cfg < 96);

    let drain = include_str!("../src/run_loop/drain.rs");
    for declaration in [
        "fn frameless_introspect_reply(",
        "fn resolve_owner_layer6_keylist(",
        "fn resolve_owner_layer6_single(",
    ] {
        let declaration_at = drain
            .find(declaration)
            .unwrap_or_else(|| panic!("missing legacy helper: {declaration}"));
        let cfg_at = drain[..declaration_at]
            .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
            .unwrap_or_else(|| panic!("legacy helper lacks default-only cfg: {declaration}"));
        assert!(
            declaration_at - cfg_at < 128,
            "stale cfg before {declaration}"
        );
    }

    let selected_reply = declaration_body(
        drain,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn route_introspect_reply_back(",
    );
    assert!(selected_reply.contains("result: dreamvm_term::OwnedTerm"));
    assert!(selected_reply.contains("residents.target_is_home_local(requester)"));
    assert!(!selected_reply.contains("OffHeapTerm"));
    assert!(!selected_reply.contains("Term::"));
}

#[test]
fn selected_purge_uses_canonical_internal_cpc_and_resume_completion() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let selected = declaration_body(
        interp,
        "#[cfg(feature = \"term-heap-kernel-migration\")]\n    fn install_callable_purge_scan(",
    );
    for required in [
        "request_internal_system_code_check",
        "install_pending_purge_scan",
        "TrapCompletion::Resume",
    ] {
        assert!(
            selected.contains(required),
            "missing selected purge law: {required}"
        );
    }
    for legacy in [
        "IntrospectReply",
        "queue_check_process_code_request",
        "push_pending_introspect",
        "CrossSchedSignal::CheckProcessCode",
        "mem::forget",
        "resume_unwind",
    ] {
        assert!(
            !selected.contains(legacy),
            "selected purge must not retain legacy or unwind authority: {legacy}"
        );
    }

    let process = include_str!("../../dreamvm-process/src/process.rs");
    let scan = declaration_body(process, "pub struct PendingPurgeScan");
    assert!(scan.contains("ProcessLivenessWait"));
    let selected_reply_at = scan
        .find("ProcessLivenessWait")
        .expect("selected purge retains canonical rootless waits");
    let selected_cfg_at = scan[..selected_reply_at]
        .rfind("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected purge waits retain their cfg");
    assert!(selected_reply_at - selected_cfg_at < 256);
}

#[test]
fn selected_internal_cpc_stops_at_acceptance_and_preserves_mixed_task_order() {
    let process = include_str!("../../dreamvm-process/src/process.rs");
    let accept = declaration_body(process, "pub fn push_pending_internal_system_code_check(");
    let predecessor_at = accept
        .find("pending_system_code_checks.len()")
        .expect("internal CPC records its public predecessor census");
    let publish_at = accept
        .find("pending_internal_system_code_checks")
        .expect("internal CPC enters its distinct pending holder");
    assert!(predecessor_at < publish_at);

    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let drain = declaration_body(interp, "fn drain_signals_inner(");
    let admission_at = drain
        .find("admit_next_selected_internal_system_task")
        .expect("the interpreter admits canonical internal CPC");
    let boundary_at = drain[admission_at..]
        .find("ResidentInternalSystemTaskServiceBoundary")
        .map(|offset| admission_at + offset)
        .expect("internal CPC acceptance stops the signal fold");
    assert!(admission_at < boundary_at);

    let kernel = include_str!("../src/process_kernel.rs");
    for (declaration, order_token) in [
        (
            "pub(crate) fn complete_running_selected_system_code_checks(",
            "*predecessors == public_index",
        ),
        (
            "pub(crate) fn complete_parked_selected_system_code_checks(",
            "request.public_predecessors() == public_index",
        ),
    ] {
        let body = declaration_body(kernel, declaration);
        let internal_at = body
            .find(order_token)
            .unwrap_or_else(|| panic!("{declaration} retains mixed-order metadata"));
        let public_at = body[internal_at..]
            .find("if let Some(delivery) = delivery")
            .map(|offset| internal_at + offset)
            .unwrap_or_else(|| panic!("{declaration} retains public CPC publication"));
        assert!(internal_at < public_at);
        assert!(body.contains("retain_first_panic"));
        assert!(!body.contains("mem::forget"));
        assert!(!body.contains("resume_unwind"));
    }

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let exit = declaration_body(table, "pub fn commit_selected_owner_exit(");
    let public_at = exit
        .find("for (public_index, failure) in pending_system_code_check_failures")
        .expect("owner exit retains public CPC order");
    let internal_at = exit[public_at..]
        .find("request.public_predecessors() == public_index")
        .map(|offset| public_at + offset)
        .expect("owner exit interleaves internal CPC at its accepted position");
    let relationships_at = exit
        .find("for publication in publications")
        .expect("owner exit retains later relationship publication");
    assert!(public_at < internal_at && internal_at < relationships_at);
    assert!(!exit.contains("mem::forget"));
    assert!(!exit.contains("resume_unwind"));
}

#[test]
fn selected_internal_cpc_is_service_gated_and_pending_spawn_safe() {
    let kernel = include_str!("../src/process_kernel.rs");
    let staging = declaration_body(kernel, "pub(crate) fn drain_selected_resident_staging(");
    let pending_spawn_at = staging
        .find("ResidentExecutionKind::PendingSpawn")
        .expect("staged ingress identifies PendingSpawn");
    let drain_at = staging
        .find("begin_guarded_resident_drain")
        .expect("active residents may consume staged ingress");
    assert!(pending_spawn_at < drain_at);
    assert!(staging.contains("return ResidentStagedDrainOutcome::PendingSpawn"));

    let native = declaration_body(kernel, "fn drain_native_process_signals_with_service(");
    let internal_at = native
        .find("next_signal_is_selected_internal_system_task")
        .expect("native/taskless service recognizes internal CPC");
    let gate_at = native[internal_at..]
        .find("if !allow_selected_system_task_service")
        .map(|offset| internal_at + offset)
        .expect("internal CPC consumption is Service-gated");
    let take_at = native[gate_at..]
        .find("take_next_selected_internal_system_task")
        .map(|offset| gate_at + offset)
        .expect("only Service authority takes the request");
    assert!(gate_at < take_at);
    let internal_end = native[take_at..]
        .find("continue;")
        .map(|offset| take_at + offset + "continue;".len())
        .expect("internal CPC service has one terminal continuation");
    let internal = &native[internal_at..internal_end];
    assert!(!internal.contains("mem::forget"));
    assert!(!internal.contains("resume_unwind"));
}

#[test]
fn selected_owner_exit_attempts_every_reply_before_physical_close() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let commit = declaration_body(table, "pub fn commit_selected_owner_exit(");
    for publication_family in [
        "for failure in introspect_failures",
        "for position in queued_reply_order",
        "for failure in system_task_failures",
        "for (public_index, failure) in pending_system_code_check_failures",
        "for request in internal_code",
        "for publication in publications",
    ] {
        assert!(
            commit.contains(publication_family),
            "owner exit omits attempt-all family: {publication_family}"
        );
    }
    let last_publication_at = commit
        .rfind("retain_first_selected_incident")
        .expect("the last hostile publication is contained");
    let close_at = commit
        .find("close.take_directory_claim()")
        .expect("the same transaction yields physical-close authority");
    assert!(last_publication_at < close_at);
    assert!(!commit.contains("mem::forget"));
    assert!(!commit.contains("resume_unwind"));

    let kernel = include_str!("../src/process_kernel.rs");
    let contain = declaration_body(
        kernel,
        "pub(crate) fn exit_process_with_contained_incident(",
    );
    assert!(contain.contains("retain_contained_publication_incident"));
    assert!(contain.contains("finish_contained_prepared_selected_resident_terminal"));
    assert!(!contain.contains("mem::forget"));
    assert!(!contain.contains("resume_unwind"));

    let retain = declaration_body(
        kernel,
        "pub(crate) fn retain_contained_publication_incident(",
    );
    assert!(retain.contains("absorb_holder_drop_panic"));

    let handoff = declaration_body(kernel, "fn finish_prepared_resident_terminal_with_claim(");
    let begin = handoff
        .find("lease.begin_close_with_claim(claim)")
        .expect("the exact directory claim begins close");
    let finish = handoff
        .find("finish_prepared_resident_close(close, prepared, hosts, fibers)")
        .expect("the claimed resident reaches the common physical tail");
    assert!(begin < finish);

    let physical = declaration_body(kernel, "fn finish_prepared_resident_close(");
    let close = physical
        .find("close.finish_contained()")
        .expect("the resident and directory close physically");
    let absorb = physical
        .find("if absorb_holder_drop_panic")
        .expect("the selected terminal chooses contained retirement");
    let retire = physical
        .find("retire_panic_contained(payload)")
        .expect("the close incident retires after physical settlement");
    assert!(close < absorb && absorb < retire);
}

#[test]
fn hostile_later_payload_drop_is_contained_without_skipping_the_suffix() {
    let kernel = include_str!("../src/process_kernel.rs");
    let unit = declaration_body(
        kernel,
        "fn retain_first_panic_contains_later_destructor_and_attempts_suffix()",
    );
    assert!(unit.contains("struct HostilePayload"));
    assert!(unit.contains("impl Drop for HostilePayload"));
    assert!(unit.contains("assert_eq!(hostile_drops.load(Ordering::SeqCst), 1)"));
    assert!(unit.contains("assert_eq!(attempts.load(Ordering::SeqCst), 3)"));
    assert!(unit.contains("the chronological first incident stays retained"));
    assert!(unit.contains("retire_panic_contained("));
}
