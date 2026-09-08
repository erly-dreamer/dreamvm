//! Source guards for selected native closure application ownership.
//!
//! These checks pin the producer-to-consumer cut: ETF is compiled before
//! scheduler ingress, the FIFO head retains the exact move-only source through
//! preparation and autoload, and the terminal imports only canonical owners.

#[test]
fn selected_native_fun_ingress_is_rootless_and_move_only() {
    let callback = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    let source = callback
        .split_once("pub struct SelectedNativeApplyFunSource")
        .expect("selected native fun source must remain present")
        .1
        .split_once("A cloneable, `Send` handle")
        .expect("selected source must precede the callback handle")
        .0;
    assert!(source.contains("Vec<SelectedEtfTermBuildRecipe>"));
    assert!(source.contains("args.iter().chain(captures)"));
    assert!(source.contains("SelectedNativeApplyFunTarget::External"));
    assert!(source.contains("SelectedNativeApplyFunTarget::Local"));
    for forbidden in ["OffHeapTerm", "dreamvm_term::Term", "ExecutionWord"] {
        assert!(
            !source.contains(forbidden),
            "selected source retained forbidden runtime state: {forbidden}"
        );
    }

    let selected_request = callback
        .split_once("SelectedNativeApplyFunSource::from_etf(")
        .expect("selected request must compile its rootless source")
        .1
        .split_once("pub async fn apply_fun")
        .expect("request_fun must precede result waiting")
        .0;
    assert!(selected_request.contains("HostOp::ApplyFunNative { token, source }"));
    assert!(!selected_request.contains("source.into_parts()"));
}

#[test]
fn scheduler_fifo_and_autoload_retain_one_canonical_owner_chain() {
    let io = include_str!("../src/io.rs");
    let state = io
        .split_once("pub(crate) enum PendingSelectedNativeApplyFunState")
        .expect("selected native fun state machine must remain present")
        .1
        .split_once("One provider-quiescence result")
        .expect("selected native fun state must precede inet state")
        .0;
    for phase in ["Source(", "Build {", "Ready {", "Spawn("] {
        assert!(state.contains(phase), "missing native fun phase {phase}");
    }
    assert!(state.contains("Vec<OwnedTerm>"));
    assert!(state.contains("PreparedResidentFiberEval"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let loop_body = drain
        .split_once("pub(super) fn drain_host_ops")
        .expect("HostOp drain must remain present")
        .1
        .split_once("Convert pending signals")
        .expect("HostOp drain must precede native signal handling")
        .0;
    let pending = loop_body
        .find("pending_selected_native_apply_fun")
        .expect("selected pending fun must gate HostOp dequeue");
    let dequeue = loop_body
        .find("take_one_bounded_host_op")
        .expect("bounded HostOp dequeue must remain present");
    assert!(
        pending < dequeue,
        "a later HostOp could overtake the pending fun"
    );

    let selected = drain
        .split_once("Retain one selected native fun callback")
        .expect("selected native fun admission must remain present")
        .1
        .split_once("Shared core of the VM-apply trampoline")
        .expect("selected native fun implementation must remain bounded")
        .0;
    for required in [
        "PendingSelectedNativeApplyFunState::Source",
        "PendingSelectedNativeApplyFunState::Build",
        "PendingSelectedNativeApplyFunState::Ready",
        "PendingSelectedNativeApplyFunState::Spawn",
        "build_off_vm_owned_plan_recoverable",
        "park_host_apply_for_autoload",
        "resolve_wire_lambda",
        "spawn_selected_fiber_eval_runner",
        "try_reserve(1)",
    ] {
        assert!(
            selected.contains(required),
            "missing selected owner join: {required}"
        );
    }
    for forbidden in [
        "OffHeapTerm::detach",
        ".into_term()",
        "resolve_wire_decoded_local_fun",
        "ReprView::Fun",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected native fun recovered a legacy term seam: {forbidden}"
        );
    }
}

#[test]
fn selected_native_fun_live_callers_use_the_callback_handle() {
    let verify = include_str!("../../dreamvm-bif-ssl/src/verify_fun.rs");
    assert!(verify.contains(".request_fun(self.fun.clone(), args)"));
    let tls = include_str!("../../dreamvm-bif-ssl/src/tls.rs");
    assert!(tls.contains(".apply_fun(sni.fun.clone(), vec![arg])"));

    let host_op = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    let apply_fun = host_op
        .split_once("ApplyFunNative {")
        .expect("native fun HostOp must remain present")
        .1
        .split_once("Arm a Rust process-home timer")
        .expect("native fun HostOp must precede timer ingress")
        .0;
    assert!(apply_fun.contains("source: crate::SelectedNativeApplyFunSource"));
}
