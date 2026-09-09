//! Source laws for selected process-exit trace preparation and publication.

#[test]
fn unsupported_selected_tracer_enablement_precedes_state_mutation() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let decoder = interp
        .split_once("fn decode_selected_process_trace_flags(")
        .expect("selected trace flag decoder remains present")
        .1
        .split_once("fn decode_selected_trace_pattern_subject(")
        .expect("selected trace flag decoder remains purpose-bounded")
        .0;
    let decoder: String = decoder.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(decoder.contains("value.as_port().ok().flatten().is_some()"));
    assert!(decoder.contains("module.as_atom()"));
    assert_eq!(
        decoder
            .matches("SelectedProcessTraceFlagsRejection::UnsupportedTracer")
            .count(),
        2,
        "port and module tracer shapes remain distinct unsupported capabilities"
    );

    let trace = interp
        .split_once("fn try_intercept_selected_trace(")
        .expect("selected trace interceptor remains present")
        .1
        .split_once("fn try_intercept_selected_trace_pattern(")
        .expect("selected trace interceptor remains purpose-bounded")
        .0;
    let trace: String = trace.chars().filter(|ch| !ch.is_whitespace()).collect();
    let reject = trace
        .find("SelectedProcessTraceFlagsRejection::UnsupportedTracer")
        .expect("unsupported selected tracer has an explicit terminal");
    let mutation = trace
        .find("update_process_trace")
        .expect("supported selected trace requests can mutate state");
    assert!(reject < mutation);
    assert!(trace[reject..mutation].contains("returnErr(self.selected_trace_notsup())"));

    let notsup = interp
        .split_once("fn selected_trace_notsup(")
        .expect("selected trace notsup materializer remains present")
        .1
        .split_once("fn finish_selected_trace_count(")
        .expect("selected trace notsup materializer remains purpose-bounded")
        .0;
    let notsup: String = notsup.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        notsup.contains("request_bif_atom_materialization(\"notsup\",17,\"erlang\",\"trace\",3)")
    );
}

#[test]
fn route_snapshot_is_explicit_priority_ordered_and_never_falls_through() {
    let trace = include_str!("../../dreamvm-bif-erlang/src/trace.rs");
    let classifier = trace
        .split_once("pub fn snapshot_selected_exit_trace(")
        .expect("the selected route classifier remains present")
        .1
        .split_once("pub enum SelectedTracePatternPublication")
        .expect("the classifier remains purpose-bounded")
        .0;
    let module = classifier.find(".module_tracers").expect("module route");
    let process = classifier.find("let Some(tracer)").expect("process route");
    assert!(module < process);
    assert!(classifier.contains("if tracer == *tracee"));
    assert!(classifier.contains("SelectedExitTraceSnapshot::UnsupportedModule"));
    assert!(!classifier.contains(".port_tracers"));
    assert!(!classifier.contains("SelectedExitTraceSnapshot::UnsupportedIp"));
    assert!(!classifier.contains("current_or_fallback"));

    let kernel = include_str!("../src/process_kernel.rs");
    let bridge = kernel
        .split_once("fn snapshot_selected_exit_trace(")
        .expect("the scheduler snapshot bridge remains present")
        .1
        .split_once("impl ResidentExitMode")
        .expect("the bridge remains purpose-bounded")
        .0;
    assert!(bridge.contains("selected process exit reached an unsupported module tracer"));
    assert!(!bridge.contains("selected process exit reached an unsupported IP tracer"));
    assert!(bridge.contains("selected exit trace lacks its explicit VM registry authority"));
}

#[test]
fn owner_exit_names_and_replaces_the_trace_reason_role() {
    let table = include_str!("../../dreamvm-process/src/table.rs");
    let preparation = table
        .split_once("pub fn prepare_selected_owner_exit<")
        .expect("selected owner-exit preparation remains present")
        .1
        .split_once("pub fn commit_selected_owner_exit(")
        .expect("preparation precedes commit")
        .0;
    for law in [
        "SelectedOwnerExitDestination::Trace",
        "usize::from(prepared_exit_trace.is_some())",
        "exit_trace_delivery",
        "detached.exit_trace.as_mut()",
        "*exit_trace = None",
    ] {
        assert!(preparation.contains(law), "missing trace owner law: {law}");
    }
    let replacement = table
        .split_once("fn replace_selected_owner_exit_reason_owners(")
        .expect("preselection replacement remains present")
        .1
        .split_once("pub fn prepare_selected_owner_exit<")
        .expect("replacement precedes preparation")
        .0;
    assert!(replacement.contains("exit_trace"));
    assert!(replacement.contains("replace_selected_owner_exit_reason"));

    let request = table
        .split_once("pub struct SelectedExitTraceRequest")
        .expect("the rootless trace request remains present")
        .1
        .split_once("enum PreparedResidentDeliveryBatch")
        .expect("the request precedes its prepared transport")
        .0;
    for forbidden in ["OffHeapTerm", "ResidentSignalRoot", "dreamvm_term::Term"] {
        assert!(
            !request.contains(forbidden),
            "rootless trace request leaked {forbidden}"
        );
    }

    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let recipe = inbox
        .split_once("pub struct ResidentExitTraceRecipe")
        .expect("the destination trace recipe remains present")
        .1
        .split_once("impl std::fmt::Debug for ResidentExitTraceRecipe")
        .expect("the recipe precedes its private debug view")
        .0;
    for forbidden in ["OffHeapTerm", "ResidentSignalRoot", "ExecutionWord"] {
        assert!(
            !recipe.contains(forbidden),
            "exit-trace recipe leaked {forbidden}"
        );
    }
    let message_class = inbox
        .split_once("let is_message = matches!(")
        .expect("guarded staging retains a message classifier")
        .1
        .split_once(";")
        .expect("message classification is bounded")
        .0;
    assert!(message_class.contains("StagedEntry::ResidentExitTrace(_)"));
    assert!(inbox.contains("prepare_guarded_owned_term_term_build("));
    assert!(inbox.contains("RetryExitTrace"));
}

#[test]
fn scheduler_snapshots_once_and_publishes_before_cleanup_and_close() {
    let kernel = include_str!("../src/process_kernel.rs");
    assert_eq!(
        kernel.matches("prepared.exit_trace = exit_trace;").count(),
        2,
        "active and off-slot selection each freeze one trace request"
    );
    let active = kernel
        .split_once("pub(crate) fn exit(\n        &mut self,\n        task:")
        .expect("the selected active terminal remains present")
        .1
        .split_once("pub(crate) fn remove_halted(")
        .expect("active exit precedes halt removal")
        .0;
    assert!(
        active
            .find("snapshot_selected_exit_trace")
            .expect("snapshot")
            < active
                .find("seal_running_resident_inbox_admission")
                .expect("terminal admission seal")
    );

    let policy = include_str!("../src/run_loop/exit_policy.rs");
    assert_eq!(
        policy
            .matches("commit_prepared_selected_exit_trace(&mut prepared)")
            .count(),
        2,
        "ordinary and contained finish both publish the trace"
    );
    for body in policy
        .split("commit_prepared_selected_exit_trace(&mut prepared)")
        .skip(1)
    {
        let cleanup = body
            .find("let cleanup =")
            .expect("scheduler cleanup follows trace");
        let close = body
            .find("finish_")
            .expect("physical close follows trace publication");
        assert!(cleanup < close);
    }

    let beam = include_str!("../src/beam.rs");
    assert_eq!(
        beam.matches("kernel.set_vm_registries(").count(),
        2,
        "primary and sibling schedulers retain the exact VM registries"
    );

    let advance = kernel
        .split_once("fn advance_claimed_selected_owner_exit(")
        .expect("the selected close driver remains present")
        .1
        .split_once("impl PreparedSelectedResidentTerminal")
        .expect("the close driver precedes the prepared terminal")
        .0;
    let lifecycle = advance
        .find("commit_prepared_selected_owner_exit_lifecycle")
        .expect("the close driver commits process lifecycle");
    let supplemental = advance
        .find("select_supplemental_roles")
        .expect("prepared selection follows lifecycle commit");
    assert!(lifecycle < supplemental);

    let lifecycle = include_str!("../../dreamvm-process/src/table.rs")
        .split_once("pub fn commit_prepared_selected_owner_exit_lifecycle(")
        .expect("the lifecycle commit remains explicit")
        .1
        .split_once("pub fn commit_selected_owner_exit(")
        .expect("lifecycle commit precedes relationship publication")
        .0;
    assert!(lifecycle.contains("process.transition_to_exiting("));
}
