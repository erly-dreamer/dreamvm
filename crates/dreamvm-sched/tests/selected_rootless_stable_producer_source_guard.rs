//! Selected rootless native-ingress authority source guard.
//!
//! This guard keeps native fibers, Rust-host processes, and selected child
//! activation on the rootless staged-inbox producer and consumer boundary. It
//! checks the exact admission, FIFO rollback, fatal containment, routed-link,
//! and wakeup call sites that make the boundary safe without borrowing a BEAM
//! heap or introducing a second rooted signal authority.

fn function_body<'a>(source: &'a str, needle: &str) -> &'a str {
    let start = source.find(needle).expect("guarded function exists");
    let open = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .expect("guarded function has a body");
    let mut depth = 0usize;
    for (offset, byte) in source.as_bytes()[open..].iter().enumerate() {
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
    panic!("guarded function body is balanced")
}

#[test]
fn selected_consumer_is_the_rootless_identity_vertical() {
    let kernel = include_str!("../src/process_kernel.rs");
    let drain = function_body(kernel, "pub(crate) fn drain_selected_resident_staging(");
    let native = drain
        .split_once("ResidentExecutionKind::Fiber | ResidentExecutionKind::RustHost =>")
        .expect("the native holder branch remains explicit")
        .1
        .split_once("ResidentExecutionKind::PendingSpawn => unreachable!()")
        .expect("the native holder branch precedes pending spawn")
        .0;

    for required in [
        "with_exact_resident(",
        "begin_guarded_resident_drain()",
        "claim_front()",
        "prepare_running_rootless_resident_inbox(front)",
        "ResidentRootlessStagedFrontPreparation::Prepared",
        "publish_running_rootless_resident_inbox(publication)",
        "ResidentStagedDrainTransaction::Parked",
        "front.seal_admission_and_retire()",
        "publication.seal_admission_and_retire()",
        "drop(drain)",
        "contain_failed_resident_staged_front(",
    ] {
        assert!(
            native.contains(required),
            "missing rootless step: {required}"
        );
    }
    for forbidden in [
        "RootCountPlan",
        "RunningRootInventory",
        "install_and_publish_running_resident_inbox",
        "with_active_beam",
        "with_taskless_gc_scope",
        "PrevalidatedResidentStagedPublication",
        "ProcessTermScope",
        "ResidentSignalRoot",
        "owner_minted_resident_abnormal",
        "ProcessLiveness",
        "IsProcessAlive",
    ] {
        assert!(
            !native.contains(forbidden),
            "rooted authority escaped into the native rootless branch: {forbidden}"
        );
    }
    assert!(drain.contains("self.exit_process(target, containment.reason)"));
}

#[test]
fn routed_ready_link_is_the_current_selected_producer() {
    let spawn = include_str!("../src/spawn_child.rs");
    let establish = function_body(spawn, "fn establish_link(");
    assert!(establish.contains("stage_exact_ready_link(child, route)"));

    let process = include_str!("../../dreamvm-process/src/table.rs");
    let stage = function_body(process, "pub fn stage_exact_ready_link(");
    assert!(stage.contains(".producer()"));
    assert!(stage.contains(".stage_relationship_signal(Signal::Link"));
    assert!(stage.contains("post_routed_wake(wake_home, current_parent)"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let fixture = function_body(
        drain,
        "fn routed_wake_handler_drains_ready_link_before_nominating_target(",
    );
    assert!(fixture.contains("stage_exact_ready_link(&child, route)"));
    assert!(fixture.contains("apply_staged_delivery_wake(parent.clone())"));
    assert!(fixture.contains("drain_native_process_signals(&parent)"));
}

#[test]
fn guarded_front_and_failure_terminal_preserve_fifo_ownership() {
    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let claim = function_body(inbox, "pub fn claim_front<'drain>(");
    assert!(claim.contains("GuardedResidentStagedFront"));
    let guard_drop = function_body(inbox, "impl Drop for GuardedResidentStagedFront<'_, '_>");
    assert!(guard_drop.contains("self.drain.reversed.push(entry)"));
    let prepared_drop = function_body(
        inbox,
        "impl Drop for GuardedResidentRootlessStagedPublication<'_, '_>",
    );
    assert!(prepared_drop.contains("publication.into_identity_staged_entry()"));
    assert!(prepared_drop.contains("front.entry.replace(entry)"));
    let fatal = function_body(inbox, "pub fn seal_admission_and_retire(");
    assert!(fatal.contains("seal_admission_and_retire_current_and_suffix"));
    let extraction = function_body(inbox, "fn seal_admission_and_retire_current_and_suffix(");
    assert!(extraction.contains("self.reversed.push(current)"));
    assert!(extraction.contains("std::mem::take(&mut self.reversed)"));
    assert!(!extraction.contains("Vec::with_capacity"));

    let kernel = include_str!("../src/process_kernel.rs");
    let contain = function_body(kernel, "fn contain_failed_resident_staged_front(");
    assert!(contain.contains("drop(retired)"));
    assert!(!contain.contains("ProcessTermScope"));
    assert!(!contain.contains("ResidentSignalRoot"));
    assert!(!contain.contains("owner_minted_resident_abnormal"));
    assert!(!contain.contains("intern("));

    let signals = include_str!("../../dreamvm-process/src/signals.rs");
    let scalar = function_body(signals, "pub fn selected_scalar_atom(&self)");
    assert!(scalar.contains("Self::SystemLimit =>"));
    assert!(scalar.contains("erly_symbols::Atom::known(\"system_limit\")"));
}

#[test]
fn every_holder_activation_nominates_admitted_rootless_work() {
    let kernel = include_str!("../src/process_kernel.rs");
    for function in [
        "pub(crate) fn activate_pending_native_fiber(",
        "pub(crate) fn activate_pending_rust_host(",
    ] {
        let body = function_body(kernel, function);
        assert!(body.contains("self.resident_has_staged_ingress(pid)"));
        assert!(body.contains("self.queue_wakeup(pid.clone())"));
    }

    let fiber = include_str!("../src/fiber.rs");
    let activate = function_body(fiber, "pub(crate) fn activate_pending_child_fiber(");
    assert!(activate.contains("resident_has_staged_ingress(pid)"));
    assert!(activate.contains("queue_wakeup(pid.clone())"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let spawn = function_body(drain, "pub(super) fn drain_spawn_intents(");
    assert!(spawn.contains("resident_has_staged_ingress(&pid)"));
    assert!(spawn.contains("queue_wakeup(pid.clone())"));
}
