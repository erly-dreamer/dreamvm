//! Source guards for selected file-device and native MFA input ownership.

#[test]
fn selected_mfa_producers_publish_only_rootless_semantic_sources() {
    let substrate = include_str!("../../dreamvm-node-substrate/src/lib.rs");
    let request_apply = substrate
        .split_once("fn request_apply(")
        .expect("the substrate MFA producer remains present")
        .1
        .split_once("fn start_timer(")
        .expect("request_apply remains purpose-bounded")
        .0;
    assert!(request_apply.contains("SelectedApplyMfaSource::from_etf("));
    assert!(request_apply.contains("HostOp::ApplyMfa"));
    assert!(request_apply.contains("source,"));
    assert!(request_apply.contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"));

    let callback = include_str!("../../dreamvm-node-substrate/src/native_callback.rs");
    let request = callback
        .split_once("pub fn request(")
        .expect("the native MFA producer remains present")
        .1
        .split_once("pub async fn apply(")
        .expect("the native request remains purpose-bounded")
        .0;
    let prepare = request
        .find("SelectedApplyMfaSource::from_etf(")
        .expect("selected native MFA compiles its source before ingress");
    let deposit = request
        .find(".insert(token, NativeCallbackSender")
        .expect("the native result sender remains token-indexed");
    let publish = request
        .find("HostOp::ApplyMfaNative { token, source }")
        .expect("selected native MFA publishes only its rootless source");
    assert!(prepare < deposit && deposit < publish);

    let carrier = include_str!("../../dreamvm-node-substrate/src/host_op.rs");
    for declaration in ["ApplyMfa {", "ApplyMfaNative {"] {
        let body = carrier
            .split_once(declaration)
            .expect("the MFA carrier remains present")
            .1
            .split_once("},")
            .expect("the MFA carrier remains one enum variant")
            .0;
        assert!(body.contains("source: crate::SelectedApplyMfaSource"));
        for raw in ["module: Atom", "function: Atom", "args: Vec<OffHeapTerm>"] {
            let index = body
                .find(raw)
                .unwrap_or_else(|| panic!("the default MFA carrier retains {raw}"));
            assert!(
                body[..index].contains("#[cfg(not(feature = \"term-heap-kernel-migration\"))]"),
                "selected carrier exposed default field {raw}"
            );
        }
    }
}

#[test]
fn selected_mfa_fifo_retains_every_phase_and_never_reconstructs_raw_terms() {
    let io = include_str!("../src/io.rs");
    let state = io
        .split_once("pub(crate) enum PendingSelectedApplyMfaState")
        .expect("the selected MFA state machine remains present")
        .1
        .split_once("One provider-quiescence result")
        .expect("the MFA state machine remains purpose-bounded")
        .0;
    for phase in ["Source(", "Build {", "Ready {", "Spawn("] {
        assert!(state.contains(phase), "missing selected MFA phase {phase}");
    }
    assert!(state.contains("Vec<OwnedTerm>"));
    assert!(state.contains("PreparedResidentFiberEval"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let host_drain = drain
        .split_once("pub(super) fn drain_host_ops")
        .expect("the HostOp drain remains present")
        .1
        .split_once("Convert pending signals")
        .expect("the HostOp drain remains purpose-bounded")
        .0;
    let pending = host_drain
        .find("pending_selected_apply_mfa.is_some()")
        .expect("the MFA continuation gates HostOp dequeue");
    let trusted = host_drain
        .find("take_one_trusted_host_op")
        .expect("the trusted HostOp dequeue remains present");
    let bounded = host_drain
        .find("take_one_bounded_host_op")
        .expect("the bounded HostOp dequeue remains present");
    assert!(pending < trusted && trusted < bounded);
    assert!(
        host_drain
            .matches("pending_selected_apply_mfa.is_some()")
            .count()
            >= 3
    );

    let selected = drain
        .split_once("Retain one selected file-device MFA source")
        .expect("selected MFA admission remains present")
        .1
        .split_once("Spawn the transient applier for a [`HostOp::ApplyFunNative`]")
        .expect("selected MFA admission remains purpose-bounded")
        .0;
    for required in [
        "PendingSelectedApplyMfaState::Source",
        "PendingSelectedApplyMfaState::Build",
        "PendingSelectedApplyMfaState::Ready",
        "PendingSelectedApplyMfaState::Spawn",
        "build_off_vm_owned_plan_recoverable",
        "apply_result_routes.try_reserve(1)",
        "spawn_selected_fiber_eval_runner_after_join",
        "io.apply_result_routes.insert(key, route)",
    ] {
        assert!(
            selected.contains(required),
            "missing selected MFA owner join: {required}"
        );
    }
    for forbidden in [
        "OffHeapTerm::detach",
        "OffHeapTerm::into_term",
        ".into_term()",
        "spawn_apply_trampoline(",
        "EntryPoint",
    ] {
        assert!(
            !selected.contains(forbidden),
            "selected MFA recovered forbidden input authority: {forbidden}"
        );
    }
}

#[test]
fn selected_mfa_route_joins_after_fallible_preparation_and_before_visibility() {
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let publication = run_loop
        .split_once("fn publish_after_join<P>(")
        .expect("the selected previsibility join remains present")
        .1
        .split_once("DirectAdmissionFailpoint")
        .expect("the previsibility join remains purpose-bounded")
        .0;
    let prepare = publication
        .find("prepare_runtime_seat(")
        .expect("resident-seat preparation remains fallible");
    let join = publication
        .find("join(&pid, payload)")
        .expect("caller authority joins at the commit edge");
    let install = publication
        .find("seat.install()")
        .expect("the private resident installs after the route");
    let visible = publication
        .find("publication.try_publish()")
        .expect("PID visibility remains the final publication step");
    assert!(prepare < join && join < install && install < visible);

    let drain = include_str!("../src/run_loop/drain.rs");
    let admission = drain
        .split_once("fn admit_selected_apply_mfa(")
        .expect("selected MFA admission remains present")
        .1
        .split_once("Spawn the transient applier for a [`HostOp::ApplyFunNative`]")
        .expect("selected MFA admission remains purpose-bounded")
        .0;
    let reserve = admission
        .find("apply_result_routes.try_reserve(1)")
        .expect("route capacity is reserved before child preparation");
    let spawn = admission
        .find("spawn_selected_fiber_eval_runner_after_join(")
        .expect("MFA admission uses the previsibility join");
    let insert = admission
        .find("io.apply_result_routes.insert(key, route)")
        .expect("the callback consumes the exact route");
    assert!(reserve < spawn && spawn < insert);
    for restored in [
        "SelectedFiberEvalJoinedAdmission::Retry(request, route)",
        "SelectedFiberEvalJoinedAdmission::Unavailable(request, route)",
        "SelectedFiberEvalJoinedAdmission::Fatal(route)",
    ] {
        assert!(
            admission.contains(restored),
            "selected rejection must retain its exact route: {restored}"
        );
    }
}

#[test]
fn selected_mfa_has_no_legacy_term_trampoline_precursor() {
    let drain = include_str!("../src/run_loop/drain.rs");
    for definition in [
        "fn apply_host_eval(",
        "fn spawn_apply_trampoline(",
        "fn spawn_apply_trampoline_ready(",
        "fn spawn_module_trace_enabled(",
    ] {
        let position = drain
            .find(definition)
            .unwrap_or_else(|| panic!("legacy default helper remains present: {definition}"));
        let prefix = &drain[..position];
        assert!(
            prefix.ends_with("#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    "),
            "selected still compiles legacy raw helper {definition}"
        );
    }
    assert!(!drain.contains("fn start_fiber_resolver("));
    assert!(drain.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n        if dreamvm_bif_erlang::trace::has_module_tracers()"
    ));
}

#[test]
fn selected_mfa_shutdown_and_empty_run_own_the_exact_continuation() {
    let beam = include_str!("../src/beam.rs");
    let shutdown = beam
        .split_once("impl Drop for Scheduler")
        .expect("scheduler shutdown remains explicit")
        .1
        .split_once("impl Scheduler")
        .expect("scheduler shutdown remains purpose-bounded")
        .0;
    let seal = shutdown
        .find("shutdown.retire_selected_ingress()")
        .expect("selected ingress closes before pending work retires");
    let take = shutdown
        .find("pending_selected_apply_mfa.take()")
        .expect("shutdown claims the exact pending selected MFA");
    assert!(seal < take);
    assert!(shutdown[take..].contains("catch_unwind"));
    assert!(shutdown[take..].contains("drop(pending)"));

    let runnable = beam
        .split_once("pub fn has_runnable_work(&self) -> bool")
        .expect("the public runnable query remains present")
        .1
        .split_once("pub fn is_online")
        .expect("the runnable query remains purpose-bounded")
        .0;
    assert!(runnable.contains("pending_selected_apply_mfa.is_some()"));

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let continuation = run_loop
        .split_once("fn selected_native_continuation_pending(&self) -> bool")
        .expect("the empty-run continuation predicate remains present")
        .1
        .split_once("fn arm_selected_native_continuation_retry")
        .expect("the continuation predicate remains purpose-bounded")
        .0;
    assert!(continuation.contains("pending_selected_apply_mfa.is_some()"));
    assert!(
        run_loop
            .matches("selected_native_continuation_pending()")
            .count()
            >= 2
    );
    assert!(run_loop.contains("self.park_for_selected_native_continuation()"));
}

#[test]
fn selected_mfa_unresolved_terminal_does_not_claim_autoload_parity() {
    let drain = include_str!("../src/run_loop/drain.rs");
    let resume = drain
        .split_once("pub(super) fn resume_host_apply_after_autoload(")
        .expect("the default autoload resume remains present")
        .1
        .split_once("Spawn the `enabled/3` stage")
        .expect("autoload resume remains purpose-bounded")
        .0;
    assert!(resume.contains("route: crate::io::ApplyResultRoute::EvalAlias"));
    assert!(resume.contains("self.fail_selected_apply_result_route(route)"));
    assert!(
        !resume.contains("continue_selected_apply_mfa"),
        "the input cut must not invent selected MFA autoload semantics"
    );
}
