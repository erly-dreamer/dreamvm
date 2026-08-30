//! Exact source contract for bounded selected fiber decode repolls.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_decode_yield_keeps_the_owner_on_the_coroutine_stack() {
    let handle = include_str!("../../dreamvm-fiber/src/handle.rs");
    let yield_slice = between(
        handle,
        "fn yield_decode_slice(&self)",
        "fn decode_owned<T: Decode>",
    );
    assert!(yield_slice.contains("record_desire(Desire::DecodeYield)"));
    assert!(yield_slice.contains("self.yielder.suspend(())"));
    assert!(yield_slice.contains("Resume::EffectDone"));
    for forbidden in ["Term", "OffHeapTerm", "OwnedTerm", "ProcessTermContext"] {
        assert!(
            !yield_slice.contains(forbidden),
            "decode yield retained {forbidden} outside the session"
        );
    }
}

#[test]
fn selected_decode_yield_arms_one_later_pass_without_resident_work() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let desire = between(
        drain,
        "Desire::DecodeYield => {",
        "Desire::SleepMs(ms) => {",
    );
    assert!(desire.contains("FiberPark::Deliver(FiberDeliver::EffectDone)"));
    for forbidden in [
        "publish_pending_trap",
        "queue_wakeup",
        "ProcessTermContext",
        "with_resident_ops",
        "mailbox",
        "inbox",
    ] {
        assert!(
            !desire.contains(forbidden),
            "decode-yield arm performed {forbidden} work"
        );
    }

    let poller = between(
        drain,
        "let publish_trap = self.apply_fiber_desire(pid, desire);",
        "} else {",
    );
    assert!(poller.contains("if !startup_terminal && publish_trap"));
    assert!(poller.contains("publish_pending_trap(pid)"));
}

#[test]
fn selected_decode_fixtures_require_more_than_one_bounded_poll() {
    let handle = include_str!("../../dreamvm-fiber/src/handle.rs");
    for test in [
        "fn selected_receive_decodes_one_canonical_owner_after_resume()",
        "fn selected_eval_parks_with_recipes_and_decodes_one_owned_return()",
    ] {
        let body = between(handle, test, "\n    #[test]");
        assert!(body.contains("Some(Desire::DecodeYield)"));
        assert!(body.contains("Resume::EffectDone"));
        assert!(body.contains("assert!(decode_yields > 0)"));
    }
}
