//! Source guards for selected port decoding and scheduler settlement.

const INTERP_MANIFEST: &str = include_str!("../../dreamvm-interp/Cargo.toml");
const INTERP_SOURCE: &str = include_str!("../../dreamvm-interp/src/lib.rs");
const SCHED_KERNEL_SOURCE: &str = include_str!("../src/process_kernel.rs");
const ROOT_INVENTORY_SOURCE: &str = include_str!("../src/root_inventory.rs");
const BEAM_SOURCE: &str = include_str!("../src/beam.rs");
const RUN_LOOP_SOURCE: &str = include_str!("../src/run_loop/mod.rs");
const RUN_LOOP_DRAIN_SOURCE: &str = include_str!("../src/run_loop/drain.rs");
const RUN_LOOP_HELPERS_SOURCE: &str = include_str!("../src/run_loop/helpers.rs");
const EXIT_POLICY_SOURCE: &str = include_str!("../src/run_loop/exit_policy.rs");
const PROCESS_INBOX_SOURCE: &str = include_str!("../../dreamvm-process/src/inbox.rs");
const PROCESS_SOURCE: &str = include_str!("../../dreamvm-process/src/process.rs");
const PROCESS_OPS_SOURCE: &str = include_str!("../../dreamvm-process/src/resident_ops.rs");
const PROCESS_TABLE_SOURCE: &str = include_str!("../../dreamvm-process/src/table.rs");
const PORT_TABLE_SOURCE: &str = include_str!("../../dreamvm-port/src/table.rs");
const TCP_SOURCE: &str = include_str!("../../dreamvm-bif-inet/src/tcp.rs");
const UDP_SOURCE: &str = include_str!("../../dreamvm-bif-inet/src/udp.rs");
const TLS_SOURCE: &str = include_str!("../../dreamvm-bif-ssl/src/tls.rs");
const CROSS_SCHED_SOURCE: &str = include_str!("../../dreamvm-resources/src/cross_sched.rs");

fn declaration_body<'a>(source: &'a str, declaration: &str) -> &'a str {
    let start = source.find(declaration).expect("declaration exists");
    let open = start + source[start..].find('{').expect("declaration opens");
    let mut depth = 0_usize;
    for (offset, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[start..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("declaration closes")
}

#[test]
fn selected_interpreter_composition_selects_the_port_protocol() {
    assert!(
        INTERP_MANIFEST.contains("dreamvm-port/term-heap-kernel-migration"),
        "the selected interpreter cannot compile the default port registry or trap ABI"
    );
}

#[test]
fn selected_scheduler_hides_the_legacy_port_message_builder() {
    let port_message = RUN_LOOP_DRAIN_SOURCE
        .find("fn port_message_term")
        .expect("default port-message builder");
    assert!(
        RUN_LOOP_DRAIN_SOURCE[..port_message]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    ")
    );
}

#[test]
fn selected_scheduler_hides_legacy_port_exit_and_down_term_builders() {
    let port_exit = RUN_LOOP_DRAIN_SOURCE
        .find("pub(crate) fn deliver_port_exit_signal")
        .expect("default natural port-exit terminal");
    assert!(
        RUN_LOOP_DRAIN_SOURCE[..port_exit]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    ")
    );

    let monitor_down = RUN_LOOP_HELPERS_SOURCE
        .find("pub(super) fn build_port_monitor_down_msg")
        .expect("default port-monitor DOWN builder");
    assert!(
        RUN_LOOP_HELPERS_SOURCE[..monitor_down]
            .ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n")
    );
}

#[test]
fn selected_lexical_port_decode_uses_only_owned_lower_recipes() {
    let intercept = declaration_body(INTERP_SOURCE, "fn try_intercept_port(");
    assert!(intercept.contains("ResidentPortSettlementRequested"));
    assert!(intercept.contains("ResidentPortCallRecipe::Ready"));
    assert!(intercept.contains("ResidentPortCall::Ports"));
    for recipe in ["OpenOwned", "CommandOwned", "ControlOwned", "SetData"] {
        assert!(
            intercept.contains(recipe),
            "missing lexical recipe {recipe}"
        );
    }
    for forbidden in [
        "selected_port_iodata(",
        "selected_port_atom_list(",
        "selected_port_string(",
        "selected_port_decode_open(",
        "try_reserve",
        "Vec::new",
        "String::from",
    ] {
        assert!(
            !intercept.contains(forbidden),
            "lexical resident read still reaches {forbidden}"
        );
    }
}

#[test]
fn selected_ports_terminal_is_consumed_once_by_the_running_scheduler() {
    let settlement = declaration_body(
        SCHED_KERNEL_SOURCE,
        "pub(crate) fn settle_running_direct_port_call",
    );
    assert!(settlement.contains("ResidentPortCallRecipe::Ready(call)"));
    assert!(settlement.contains("matches!(&call, ResidentPortCall::Ports)"));
    assert!(settlement.contains("invoke_resident_port_call(call, port_table, handle)"));
    assert!(settlement.contains("ResidentPortBuildPlan::Ports(ports)"));
    assert!(settlement.contains("arm_direct_port_call(request)"));
    assert!(settlement.contains("finish_direct_port_return_build(armed, built)"));
    assert!(!settlement.contains("ResidentStatelessBifRequest"));

    let request = declaration_body(INTERP_SOURCE, "pub struct ResidentPortSettlementRequest");
    assert!(!request.contains("ExecutionWord"));
    assert!(!request.contains("Term"));
    assert!(!request.contains("OffHeap"));

    let armed = declaration_body(
        INTERP_SOURCE,
        "pub struct ArmedResidentPortSettlementRequest",
    );
    assert!(armed.contains("request: ResidentPortSettlementRequest"));
    let commit = declaration_body(INTERP_SOURCE, "fn commit_direct_port_word");
    assert!(commit.contains("commit_direct_port_continuation(request)"));
    assert!(!commit.contains("Result<"));
}

#[test]
fn selected_port_notsup_exception_does_not_advance_and_cancels_tail_credit() {
    let settlement = declaration_body(
        SCHED_KERNEL_SOURCE,
        "pub(crate) fn settle_running_direct_port_call",
    );
    let open = &settlement[settlement
        .find("ResidentPortCallRecipe::OpenOwned")
        .expect("selected open settlement")..];
    let notsup = open
        .find("ResidentPortCallError::Notsup")
        .expect("selected open preserves notsup");
    let prepare = open
        .find("prepare_selected_port_open")
        .expect("ordinary selected open reserves a table slot");
    let arm = open
        .find("arm_direct_port_call(request)")
        .expect("the notsup exception arms the exact request");
    let finish = open
        .find("finish_direct_port_exception(armed, exception)")
        .expect("the notsup exception consumes the armed request");
    assert!(notsup < prepare && prepare < arm && arm < finish);
    assert!(open[notsup..arm].contains("bif_error_with_synthetic_frame(17)"));

    let terminal = declaration_body(INTERP_SOURCE, "pub fn finish_direct_port_exception");
    let compact: String = terminal.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(compact.contains("ifrequest.tail{"));
    assert!(compact.contains("assert!(self.direct_tail_return_pending);"));
    assert!(compact.contains("self.direct_tail_return_pending=false;"));
    assert!(compact.contains("self.install_resident_exception(exception);"));
    assert!(!compact.contains("self.ip="));
    assert!(!compact.contains("commit_direct_port_continuation"));
}

#[test]
fn selected_port_trap_installs_only_an_already_armed_continuation() {
    let settlement = declaration_body(
        SCHED_KERNEL_SOURCE,
        "pub(crate) fn settle_running_direct_port_call",
    );
    let trap = settlement
        .find("SelectedTrapAdmission::Trap(future)")
        .expect("selected port trap branch");
    let arm = settlement[trap..]
        .find("arm_direct_port_call(request)")
        .map(|offset| trap + offset)
        .expect("trap continuation arm");
    let disposition = settlement[trap..]
        .find("RunningSelectedPortSettlement::Trap")
        .map(|offset| trap + offset)
        .expect("trap disposition");
    assert!(arm < disposition);

    let run = declaration_body(RUN_LOOP_SOURCE, "fn run_one_slot(");
    let install = run
        .find("install_pending_trap(&erl_pid, future)")
        .expect("pending port trap installation");
    let finish = run
        .find("finish_direct_port_trap(request)")
        .expect("infallible port continuation finish");
    assert!(install < finish);
    assert!(!run[finish..].starts_with(".is_err()"));
}

#[test]
fn selected_bang_close_uses_the_canonical_send_source_and_effect_terminal() {
    let detach = declaration_body(
        ROOT_INVENTORY_SOURCE,
        "pub(crate) fn advance_exact_resident_send_source_detach",
    );
    assert!(detach.contains("start_exact_resident_port_send_source_detach"));
    assert!(detach.contains("selected_port_send_projects_command_data"));
    assert!(detach.contains("selected_port_send_includes_message_return"));

    let settlement = declaration_body(SCHED_KERNEL_SOURCE, "fn finish_prepared_selected_port_send");
    let start = settlement
        .find("dreamvm_port::ResidentPortBang::Close { connected } => {")
        .expect("selected bang-close arm");
    let end = settlement[start..]
        .find("dreamvm_port::ResidentPortBang::Connect")
        .map(|offset| start + offset)
        .expect("selected bang-close arm end");
    let close = &settlement[start..end];

    assert!(close.contains("prepare_port_bang_close(&port, &connected)"));
    assert!(
        close.find("commit_prepared_selected_send_traces").unwrap()
            < close.find("prepared.commit(&handle, &normal)").unwrap()
    );
    for retirement in [
        "closed.into_parts()",
        "catch_unwind",
        "for source in [port_data, command_data, return_message]",
        "drop(source)",
        "drop(normal)",
        "finish_selected_beam_send_after_publication",
    ] {
        assert!(
            close.contains(retirement),
            "selected bang close lost {retirement}"
        );
    }
    assert!(!close.replace("OwnedTerm::", "").contains("Term::"));
    assert!(!close.contains("OffHeapTerm"));
    assert!(!INTERP_SOURCE.contains("ResidentPortCallRecipe::SendMessage"));
    assert!(!SCHED_KERNEL_SOURCE.contains("decode_running_selected_port_send"));
}

#[test]
fn selected_monitor_origin_reserves_before_borrowed_commit() {
    let prepared = declaration_body(PROCESS_SOURCE, "pub struct PreparedPortMonitorOrigin");
    assert!(prepared.contains("&'process mut Process"));
    assert!(prepared.contains("monitor_ref: DreamRef"));

    let prepare = declaration_body(PROCESS_SOURCE, "pub fn prepare_port_monitor_origin");
    assert!(prepare.contains("port_monitors_out.try_reserve(1)?"));
    assert!(
        prepare.find("try_reserve(1)").unwrap()
            < prepare.find("Ok(Some(PreparedPortMonitorOrigin").unwrap()
    );

    let commit = declaration_body(
        PROCESS_SOURCE,
        "pub fn commit(self, monitor: PortMonitorOut)",
    );
    assert!(commit.contains("port_monitors_out"));
    assert!(commit.contains("insert(self.monitor_ref, monitor)"));
    assert!(!commit.contains("try_reserve"));

    let inspect = declaration_body(PROCESS_SOURCE, "pub fn selected_port_monitor_origin");
    assert!(inspect.contains("Option<PortMonitorOut>"));
    assert!(inspect.contains(".cloned()"));
    assert!(!inspect.contains("Term"));

    let take = declaration_body(PROCESS_SOURCE, "pub fn take_selected_port_monitor_origin");
    assert!(take.contains("Option<PortMonitorOut>"));
    assert!(take.contains(".remove(monitor_ref)"));
    assert!(!take.contains("Term"));
}

#[test]
fn selected_demonitor_classifies_and_settles_every_port_down_location() {
    let selected_decode = INTERP_SOURCE
        .rfind("fn try_intercept_demonitor_port")
        .expect("selected demonitor decoder");
    let decode = declaration_body(
        &INTERP_SOURCE[selected_decode..],
        "fn try_intercept_demonitor_port",
    );
    assert!(decode.contains("port_monitor_target"));
    assert!(decode.contains("has_pending_monitor_down"));
    assert!(decode.contains("has_exact_current_delivered_monitor_down"));
    assert!(decode.contains("if !active && !pending && !delivered"));

    let settle = declaration_body(
        SCHED_KERNEL_SOURCE,
        "pub(crate) fn settle_running_direct_port_call",
    );
    let start = settle
        .find("ResidentPortCallRecipe::Demonitor { reference, options }")
        .expect("selected demonitor settlement arm");
    let end = settle[start..]
        .find("ResidentPortCallRecipe::Unlink")
        .map(|offset| start + offset)
        .expect("selected demonitor settlement end");
    let demonitor = &settle[start..end];
    assert!(demonitor.contains("prepare_port_demonitor"));
    assert!(demonitor.contains("prepared.was_active()"));
    assert!(demonitor.contains("prepare_direct_port_atom_return"));
    assert!(demonitor.contains("arm_direct_port_call"));
    assert!(
        demonitor.find("finish_direct_port_return_word").unwrap()
            < demonitor.find("prepared.commit()").unwrap()
    );
    assert!(demonitor.contains("take_selected_port_monitor_origin"));
    assert!(demonitor.contains("remove_exact_current_delivered_monitor_down"));
    assert!(demonitor.contains("pending_down.retire()"));
    assert!(demonitor.contains("PostpublicationIncident"));
    assert!(!demonitor.contains("Term::"));
    assert!(!demonitor.contains("OffHeapTerm"));
}

#[test]
fn selected_scheduler_commits_guarded_port_sources_only_after_publication() {
    let busy = declaration_body(EXIT_POLICY_SOURCE, "pub(super) fn flush_busy_port_suspends");
    assert!(busy.contains("guard_busy_suspends()"));
    assert!(busy.contains("prepare_selected_busy_port_plan"));
    assert!(busy.contains("publish_selected_message_build_plan"));
    assert!(
        busy.find("publish_selected_message_build_plan").unwrap()
            < busy.find(".commit_front()").unwrap()
    );
    assert!(busy.contains("Err(_) => break"));

    let selected_downs = EXIT_POLICY_SOURCE
        .rfind("pub(super) fn flush_port_monitor_downs")
        .expect("selected port DOWN drain");
    let downs = declaration_body(
        &EXIT_POLICY_SOURCE[selected_downs..],
        "pub(super) fn flush_port_monitor_downs",
    );
    assert!(downs.contains("guard_monitor_downs()"));
    assert!(downs.contains("prepare_selected_port_monitor_down_plan"));
    assert!(downs.contains("publish_selected_message_owned_build_plan"));
    assert!(
        downs
            .find("publish_selected_message_owned_build_plan")
            .unwrap()
            < downs.find(".commit_front()").unwrap()
    );
    assert!(downs.contains("take_selected_port_monitor_origin"));
    assert!(downs.contains("down.retire()"));
    assert!(downs.contains("retire_panic_contained"));
    assert!(downs.contains("resident_is_alive_observed"));
    assert!(downs.contains("CrossSchedSignal::PortMonitorDown"));
    assert!(
        downs.find("try_route_cross_sched(signal)").unwrap()
            < downs.find(".commit_front()").unwrap()
    );

    let routed = declaration_body(
        RUN_LOOP_DRAIN_SOURCE,
        "fn apply_selected_cross_sched_delivery",
    );
    let routed_start = routed
        .find("CrossSchedSignal::PortMonitorDown")
        .expect("selected routed port DOWN consumer");
    let routed_end = routed[routed_start..]
        .find("CrossSchedSignal::Exit")
        .map(|offset| routed_start + offset)
        .expect("selected routed port DOWN arm end");
    let routed = &routed[routed_start..routed_end];
    assert!(routed.contains("reason,"));
    assert!(!routed.contains("reason: reason.clone()"));
    assert_eq!(
        routed
            .matches("restore_routed_port_monitor_down(down)")
            .count(),
        2
    );
    assert!(routed.contains("publish_selected_message_owned_build_plan"));
    assert!(routed.contains("take_selected_port_monitor_origin"));
    assert!(routed.contains("down.retire()"));

    let carrier_drop = declaration_body(
        CROSS_SCHED_SOURCE,
        "impl Drop for CrossSchedPortMonitorDown",
    );
    assert!(carrier_drop.contains("self.reason.take()"));
    assert!(carrier_drop.contains("catch_unwind"));
    assert!(carrier_drop.contains("std::mem::forget(incident)"));

    let drain = declaration_body(
        RUN_LOOP_DRAIN_SOURCE,
        "pub(crate) fn deliver_async_io_messages",
    );
    let start = drain
        .find("let mut deliveries = match self.io.port_table.guard_port_deliveries()")
        .expect("selected guarded port delivery consumer");
    let end = drain[start..]
        .find("// --- OS signals")
        .map(|offset| start + offset)
        .expect("selected port delivery consumer end");
    let selected = &drain[start..end];
    assert!(selected.contains("prepare_selected_port_message_plan"));
    assert!(selected.contains("publish_selected_message_build_plan"));
    let publication = selected
        .find("publish_selected_message_build_plan")
        .unwrap();
    assert!(selected[publication..].find(".commit_front()").is_some());
    assert!(selected.contains("delivery.retire()"));
    assert!(selected.contains("prepare_selected_natural_port_exit"));
    assert!(
        selected.find("prepare_selected_natural_port_exit").unwrap()
            < selected.find("commit_natural_exit_front()").unwrap()
    );
    assert!(selected.contains("commit_selected_natural_port_exit"));
    assert!(!selected.contains("Term::"));
    assert!(!selected.contains("OffHeapTerm"));
}

#[test]
fn selected_active_slot_retires_every_closed_port_owner() {
    let start = RUN_LOOP_SOURCE
        .rfind("fn close_owned_ports_with_reason(")
        .expect("selected active-slot close helper");
    let close = declaration_body(
        &RUN_LOOP_SOURCE[start..],
        "fn close_owned_ports_with_reason(",
    );
    for required in [
        "prepare_close_ports_for_owner",
        ".commit_contained(reason)",
        "committed.into_parts()",
        "closed.into_parts()",
        "unregister_port(&port)",
        "catch_unwind",
        "drop(port_data)",
        "resume_unwind(incident)",
    ] {
        assert!(
            close.contains(required),
            "active-slot close lost selected retirement law: {required}"
        );
    }
}

#[test]
fn selected_resource_free_exit_does_not_require_a_tokio_runtime() {
    let selected = EXIT_POLICY_SOURCE
        .rfind("pub(super) fn close_owned_ports_with_reason(")
        .map(|start| &EXIT_POLICY_SOURCE[start..])
        .expect("selected owner-close terminal");
    let close = declaration_body(selected, "pub(super) fn close_owned_ports_with_reason(");
    let prepare = close
        .find("prepare_close_ports_for_owner(pid)?")
        .expect("port retirement prepares its complete cohort");
    let classify = close
        .find("let has_external_resources = !prepared_ports.is_empty()")
        .expect("runtime admission follows exact resource classification");
    let runtime = close
        .find("tokio::runtime::Handle::try_current()")
        .expect("a nonempty cohort still requires the current runtime");
    let commit = close
        .find("prepared_ports.commit_contained(reason)")
        .expect("the empty or nonempty port cohort commits once");
    assert!(prepare < classify && classify < runtime && runtime < commit);
    assert!(close.contains("if has_external_resources"));
    assert!(close.contains("if let Some(handle) = handle.as_ref()"));
    for predicate in [
        "tcp_registry.has_resources_owned_by(pid)",
        "udp_registry.has_resources_owned_by(pid)",
        "tls_registry.has_resources_owned_by(pid)",
    ] {
        assert!(
            close.contains(predicate),
            "owner resource classification lost {predicate}"
        );
    }

    let prepared = declaration_body(PORT_TABLE_SOURCE, "impl PreparedPortOwnerClose<'_>");
    assert!(prepared.contains("pub fn is_empty(&self) -> bool"));
    for source in [TCP_SOURCE, UDP_SOURCE, TLS_SOURCE] {
        let predicate = declaration_body(source, "pub fn has_resources_owned_by(");
        assert!(predicate.contains("Some(owner)"));
        assert!(predicate.contains(".values()"));
    }
}

#[test]
fn selected_owner_close_prepares_every_fallible_cohort_before_mutation() {
    let prepare = declaration_body(PORT_TABLE_SOURCE, "pub fn prepare_close_ports_for_owner(");
    assert_eq!(
        prepare.matches("try_reserve_exact").count(),
        3,
        "OS, RAM-file, and displaced-result cohorts reserve separately"
    );
    assert!(prepare.contains("reserve_selected_monitor_downs(down_count)?"));
    assert!(prepare.contains("Ok(PreparedPortOwnerClose"));
    assert!(!prepare.contains(".remove("));

    let commit = declaration_body(PORT_TABLE_SOURCE, "impl PreparedPortOwnerClose<'_>");
    let commit: String = commit.split_whitespace().collect();
    for required in [
        "self.table.ports.remove(&key)",
        "self.table.ram_files.remove(&key)",
        "self.table.drain_monitors_to_downs",
        "port.close_on_admitting_runtime()",
        "self.closed.push(SelectedClosedPort",
    ] {
        assert!(
            commit.contains(required),
            "prepared owner close lost capacity-complete commit step: {required}"
        );
    }
    assert!(!commit.contains("self.table.ip_tracers"));
}

#[test]
fn selected_process_close_reparks_before_physical_resident_removal() {
    for declaration in [
        "pub(super) fn finish_prepared_selected_process_immediately(",
        "fn finish_contained_prepared_selected_process_immediately(",
    ] {
        let finish = declaration_body(EXIT_POLICY_SOURCE, declaration);
        let port_prepare = finish
            .find("self.close_owned_ports_with_reason")
            .expect("selected process close prepares port retirement");
        let physical_close = finish
            .find("finish_prepared_selected_resident_terminal(prepared)")
            .or_else(|| {
                finish.find("finish_contained_prepared_selected_resident_terminal(prepared)")
            })
            .expect("selected process close retains one physical terminal");
        assert!(port_prepare < physical_close);
        for required in [
            "Ok(Err(_))",
            "park_prepared_selected_owner_exit_retry",
            "self.schedule_timer_wake(delay)",
            "return None",
        ] {
            assert!(
                finish.contains(required),
                "selected process close lost retry law: {required}"
            );
        }
    }

    let park = declaration_body(
        SCHED_KERNEL_SOURCE,
        "pub(crate) fn park_prepared_selected_owner_exit_retry(",
    );
    let take_retry = park
        .find("prepared.take_retry()")
        .expect("the prepared terminal retains its exact retry insertion");
    let closing_lease = park
        .find("lease_selected_closing(&prepared.closing, &prepared.owner_exit)")
        .expect("the retry reacquires the exact closing resident capability");
    assert!(take_retry < closing_lease);
    assert!(
        park.find("PendingSelectedResidentTerminal::PreparedContainment")
            .unwrap()
            < park.find("lease.commit_pending(retry)").unwrap()
    );
}

#[test]
fn selected_halt_uses_the_no_cohort_shutdown_close_before_removal() {
    let shutdown = declaration_body(RUN_LOOP_SOURCE, "fn shutdown_close_owned_ports(");
    for required in [
        "shutdown_close_ports_for_owner",
        "closed.into_parts()",
        "unregister_port(&port)",
        "retire_panic_contained(incident)",
    ] {
        assert!(
            shutdown.contains(required),
            "selected halt shutdown lost exact owner retirement: {required}"
        );
    }

    let halt = declaration_body(RUN_LOOP_SOURCE, "Err(InterpError::HaltCalled) =>");
    let ordinary = halt
        .find("slot.close_owned_ports(&mut active_kernel, &erl_pid)")
        .expect("selected halt first tries the ordinary prepared close");
    let shutdown = halt
        .find("slot.shutdown_close_owned_ports(&mut active_kernel, &erl_pid)")
        .expect("selected halt contains recoverable close refusal");
    let removal = halt[shutdown..]
        .find("active_kernel.remove_halted()")
        .map(|offset| shutdown + offset)
        .expect("selected halt retains one physical removal");
    assert!(ordinary < shutdown);
    assert!(shutdown < removal);
    assert!(halt.contains("match port_close"));
    let down_retire = halt
        .find("shutdown_retire_monitor_downs()")
        .expect("selected halt retires every queued port DOWN");
    assert!(shutdown < down_retire);
    assert!(down_retire < removal);
    assert!(halt.contains("slot.shutdown_retire_owned_ets_tables(&erl_pid)"));
    assert!(
        halt.find("slot.shutdown_retire_owned_ets_tables(&erl_pid)")
            .unwrap()
            < removal
    );
}

#[test]
fn selected_scheduler_drop_has_no_partial_worker_retirement_policy() {
    let drop = declaration_body(BEAM_SOURCE, "impl Drop for Scheduler");
    for forbidden in [
        "claim_scheduler_retirement",
        "shutdown_close_ports_for_owner",
        "prepare_close_ports_for_owner",
        "flush_port_monitor_downs",
        "shutdown_owner_without_heir",
        "handle_owner_exit",
    ] {
        assert!(
            !drop.contains(forbidden),
            "partial Drop policy returned: {forbidden}"
        );
    }
    assert!(drop.contains("shutdown.halt_resident(&pid)"));
    assert!(drop.contains("release_scheduler_owner()"));
}

#[test]
fn selected_port_exit_prepares_stable_publication_before_close() {
    let prepare = declaration_body(PROCESS_TABLE_SOURCE, "pub fn prepare_resident_port_exit");
    assert!(prepare.contains("prepare_resident_delivery_route(target)"));
    assert!(prepare.contains("PreparedResidentSignalBatch::try_port_exit"));
    assert!(prepare.contains("target == sender"));
    assert!(
        prepare.find("prepare_resident_delivery_route").unwrap()
            < prepare.find("try_port_exit").unwrap()
    );

    let batch = declaration_body(PROCESS_INBOX_SOURCE, "pub(crate) fn try_port_exit");
    assert!(batch.contains("PreparedOwnedBatch::try_with_capacity(1)"));
    assert!(batch.contains("OwnedTermCohort::reserve_exact_storage(1)"));
    assert!(batch.contains("storage.push(reason.clone())"));
    assert!(
        batch.find("reserve_exact_storage(1)").unwrap() < batch.find("reason.clone()").unwrap()
    );
    assert!(!batch.contains("Term::"));
    assert!(!batch.contains("OffHeapTerm"));

    let self_drain = declaration_body(
        PROCESS_OPS_SOURCE,
        "pub fn arm_exact_current_port_self_signal_drain",
    );
    assert!(self_drain.contains("self.backend.arm_pending_self_signal_drain()"));
}
