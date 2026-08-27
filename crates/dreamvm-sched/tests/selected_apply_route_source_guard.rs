//! Source guards for the selected transient-apply failure terminal.

#[test]
fn selected_apply_routes_converge_without_a_term_delivery_projection() {
    let source = include_str!("../src/run_loop/drain.rs");
    let selected_result = source
        .split_once("Consume one selected transient-applier result")
        .expect("selected result route must remain present")
        .1
        .split_once("Deliver a transient applier's outcome")
        .expect("selected result route must precede default delivery")
        .0;
    assert!(selected_result.contains("result: OwnedTerm"));
    assert!(selected_result.contains("self.fail_selected_apply_result_route(route)"));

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
        "ApplyResultRoute::Device",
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
fn selected_normal_and_exceptional_results_share_one_terminal() {
    let source = include_str!("../src/run_loop/drain.rs");
    let selected_exception = source
        .split_once("Consume one selected transient-applier exception")
        .expect("selected exception route must remain present")
        .1
        .split_once("fn deliver_fiber_eval_return")
        .expect("selected exception route must precede default eval delivery")
        .0;
    assert!(selected_exception.contains("reason: OwnedTerm"));
    assert!(selected_exception.contains("stacktrace: OwnedTerm"));
    assert!(selected_exception.contains("caught_reason: OwnedTerm"));
    assert!(selected_exception.contains("self.fail_selected_apply_result_route(route)"));
}

#[test]
fn a_closed_native_callback_route_reports_cancelled() {
    let source = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    assert!(source.contains("rx.await.map_err(|_| NativeCallbackError::Cancelled)"));
}
