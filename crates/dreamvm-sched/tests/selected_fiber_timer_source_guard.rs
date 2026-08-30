//! Source guards for the selected native-fiber timer arm transaction.

use std::fs;
use std::path::Path;

fn sched_source(path: &str) -> String {
    fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(path))
        .unwrap_or_else(|error| panic!("failed to read scheduler source {path}: {error}"))
}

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
                depth = depth.checked_sub(1).expect("declaration braces balance");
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
fn timer_holder_is_move_only_owned_and_scalar() {
    let task = sched_source("task.rs");
    let holder = declaration_body(&task, "pub(crate) struct PendingResidentFiberTimerArm");
    for required in [
        "SelectedTimerDestination",
        "deadline: u64",
        "timer_ref: dreamvm_term::Ref",
        "DeliveryKind",
        "PendingResidentFiberTimerSource",
    ] {
        assert!(
            holder.contains(required),
            "missing timer holder field: {required}"
        );
    }
    for forbidden in [
        "ExecutionWord",
        "OffHeapTerm",
        "Term,",
        "ProcessTerm",
        "Clone",
    ] {
        assert!(
            !holder.contains(forbidden),
            "timer holder regained forbidden authority: {forbidden}"
        );
    }
    let drop = declaration_body(&task, "impl Drop for PendingResidentFiberTimerArm");
    assert!(drop.contains("catch_unwind"));
    assert!(drop.contains("retire_panic_contained"));
}

#[test]
fn timer_ingress_freezes_identity_and_deadline_before_install() {
    let drain = sched_source("run_loop/drain.rs");
    let ingress = declaration_body(&drain, "fn apply_selected_fiber_timer(");
    for required in [
        "SelectedTimerDestination::Pid(target)",
        "SelectedTimerDestination::Name(name)",
        "is_local_node(node.atom())",
        "let now = dreamvm_timer::now_ms()",
        "now.saturating_add(delay)",
        "reserve_selected_timer_ref()",
        "PendingResidentFiberTimerArm::new(",
        "PendingResidentMaterialization::FiberTimerArm(pending)",
        "schedule_timer_wake(wake_in_ms)",
    ] {
        assert!(
            ingress.contains(required),
            "missing ingress law: {required}"
        );
    }
    assert!(
        ingress.find("let now = dreamvm_timer::now_ms()").unwrap()
            < ingress.find("reserve_selected_timer_ref()").unwrap()
    );
    assert!(
        ingress.find("reserve_selected_timer_ref()").unwrap()
            < ingress
                .find("PendingResidentMaterialization::FiberTimerArm(pending)")
                .unwrap()
    );
}

#[test]
fn owner_build_is_bounded_and_wheel_commit_is_last() {
    let kernel = sched_source("process_kernel.rs");
    let settle = declaration_body(
        &kernel,
        "pub(crate) fn prepare_running_selected_fiber_timer(",
    );
    for required in [
        "PendingResidentFiberTimerSource::Wrap(payload)",
        "SelectedEncodeRecipe::try_from_owned((",
        "PendingResidentFiberTimerSource::Final(",
        "reserve_selected_timer_insertion()",
        "build_running_native_send_source(task, heap_scope, source)",
        "commit_selected_timer(",
        "FiberDeliver::TimerArmed(timer_ref)",
    ] {
        assert!(
            settle.contains(required),
            "missing settlement law: {required}"
        );
    }
    assert!(
        settle.find("reserve_selected_timer_insertion()").unwrap()
            < settle
                .find("build_running_native_send_source(task, heap_scope, source)")
                .unwrap()
    );
    assert!(
        settle
            .find("build_running_native_send_source(task, heap_scope, source)")
            .unwrap()
            < settle.find("commit_selected_timer(").unwrap()
    );
    for forbidden in [
        "arm_native_timer",
        "OffHeapTerm",
        "ExecutionWord",
        "Term::tuple",
    ] {
        assert!(
            !settle.contains(forbidden),
            "selected settlement regained a legacy path: {forbidden}"
        );
    }
}

#[test]
fn timer_body_is_published_only_after_arm_settlement() {
    let run_loop = sched_source("run_loop/mod.rs");
    let timer_arm = declaration_body(
        &run_loop,
        "PendingResidentMaterialization::FiberTimerArm(pending) =>",
    );
    assert!(timer_arm.contains("prepare_running_selected_fiber_timer("));
    assert!(timer_arm.contains("RunningResidentFiberTimerSettlement::Ready("));
    assert!(timer_arm.contains("PendingResidentMaterializationAttempt::FiberDeliver(deliver)"));
    assert!(timer_arm.contains("RunningResidentFiberTimerSettlement::Retry("));
    assert!(timer_arm.contains("PendingResidentMaterialization::FiberTimerArm(pending)"));
}

#[test]
fn fired_timer_retains_one_fifo_head_across_every_retry_stage() {
    let kernel = sched_source("process_kernel.rs");
    let holder = declaration_body(&kernel, "struct PendingSelectedTimerDelivery");
    assert!(holder.contains("Option<PendingSelectedTimerDeliveryState>"));
    let states = declaration_body(&kernel, "enum PendingSelectedTimerDeliveryState");
    for required in [
        "Due",
        "Resolved",
        "Routed",
        "Prepared",
        "OwnedTerm",
        "ResidentStagedMessage",
        "PreparedResidentSignalDelivery",
    ] {
        assert!(
            states.contains(required),
            "missing fired-head state: {required}"
        );
    }
    for forbidden in ["ExecutionWord", "OffHeapTerm", "dreamvm_term::Term"] {
        assert!(
            !states.contains(forbidden),
            "fired timer regained forbidden authority: {forbidden}"
        );
    }
    let drop = declaration_body(&kernel, "impl Drop for PendingSelectedTimerDelivery");
    assert!(drop.contains("catch_unwind"));
    assert!(drop.contains("retire_panic_contained"));
}

#[test]
fn selected_expiry_freezes_name_then_uses_common_delivery() {
    let kernel = sched_source("process_kernel.rs");
    let selected = &kernel[kernel
        .find("/// Advance one selected fired timer")
        .expect("selected timer expiry declaration")..];
    let expiry = declaration_body(
        selected,
        "pub(crate) fn expire_timers(&mut self, now: u64) -> usize",
    );
    for required in [
        "take_next_expired_timer(now)",
        "SelectedTimerDestination::Name(name)",
        "whereis_name(&AtomIndex::pack(name, 0, 0))",
        "PendingSelectedTimerDeliveryState::Resolved",
        "prepare_resident_delivery_route(&target)",
        "try_from_selected_timer_payload(",
        "prepare_user_message_recover(message)",
        "commit_prepared_resident_signal_delivery(owner, delivery)",
        "pending_selected_timer_delivery = Some(pending)",
    ] {
        assert!(expiry.contains(required), "missing expiry law: {required}");
    }
    assert!(
        expiry.find("take_next_expired_timer(now)").unwrap()
            < expiry
                .find("PendingSelectedTimerDeliveryState::Resolved")
                .unwrap()
    );
    assert!(
        expiry
            .find("prepare_resident_delivery_route(&target)")
            .unwrap()
            < expiry.find("try_from_selected_timer_payload(").unwrap()
    );
    assert!(
        expiry.find("try_from_selected_timer_payload(").unwrap()
            < expiry
                .find("prepare_user_message_recover(message)")
                .unwrap()
    );
    assert!(
        expiry
            .find("prepare_user_message_recover(message)")
            .unwrap()
            < expiry
                .find("commit_prepared_resident_signal_delivery(owner, delivery)")
                .unwrap()
    );
}

#[test]
fn selected_control_expiry_uses_exact_stale_ref_terminals() {
    let kernel = sched_source("process_kernel.rs");
    let selected = &kernel[kernel
        .find("/// Advance one selected fired timer")
        .expect("selected timer expiry declaration")..];
    let expiry = declaration_body(
        selected,
        "pub(crate) fn expire_timers(&mut self, now: u64) -> usize",
    );
    assert!(expiry.contains("fire_receive_timeout(&target, &timer_ref)"));
    assert!(expiry.contains("fire_fiber_wake(&target, &timer_ref)"));
    assert!(expiry.contains("DeliveryKind::AwaitTimeout => {}"));

    let run_loop = sched_source("run_loop/mod.rs");
    assert!(run_loop.contains("has_pending_selected_timer_delivery()"));
    let deadline = declaration_body(&kernel, "pub(crate) fn next_scheduler_deadline(");
    assert!(deadline.contains("pending_selected_timer_delivery"));
    assert!(deadline.contains("then(dreamvm_timer::now_ms)"));
}
