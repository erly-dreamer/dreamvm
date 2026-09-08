//! Source guards for selected port decoding and scheduler settlement.

const INTERP_MANIFEST: &str = include_str!("../../dreamvm-interp/Cargo.toml");
const INTERP_SOURCE: &str = include_str!("../../dreamvm-interp/src/lib.rs");
const SCHED_KERNEL_SOURCE: &str = include_str!("../src/process_kernel.rs");
const RUN_LOOP_SOURCE: &str = include_str!("../src/run_loop/mod.rs");
const RUN_LOOP_DRAIN_SOURCE: &str = include_str!("../src/run_loop/drain.rs");
const EXIT_POLICY_SOURCE: &str = include_str!("../src/run_loop/exit_policy.rs");
const PROCESS_INBOX_SOURCE: &str = include_str!("../../dreamvm-process/src/inbox.rs");
const PROCESS_SOURCE: &str = include_str!("../../dreamvm-process/src/process.rs");
const PROCESS_OPS_SOURCE: &str = include_str!("../../dreamvm-process/src/resident_ops.rs");
const PROCESS_TABLE_SOURCE: &str = include_str!("../../dreamvm-process/src/table.rs");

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
        "close_ports_for_owner_owned_reason",
        "closed.into_parts()",
        "unregister_port(&port)",
        "catch_unwind",
        "drop(port_data)",
        "retire_panic_contained(incident)",
    ] {
        assert!(
            close.contains(required),
            "active-slot close lost selected retirement law: {required}"
        );
    }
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
