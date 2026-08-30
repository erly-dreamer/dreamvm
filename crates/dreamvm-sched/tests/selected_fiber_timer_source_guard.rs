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
