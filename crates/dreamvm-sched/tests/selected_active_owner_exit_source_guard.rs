//! Source guards for active BEAM selected owner-exit completion.

#[test]
fn selected_active_exit_retains_one_post_close_completion() {
    let kernel = include_str!("../src/process_kernel.rs");
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let policy = include_str!("../src/run_loop/exit_policy.rs");
    let beam = include_str!("../src/beam.rs");

    assert!(beam.contains("pub enum SchedulerExitReason"));
    assert!(beam.contains("Abnormal(dreamvm_term::OwnedTerm)"));
    assert!(beam.contains("pub type SchedulerExitReason = ExitReason"));

    let completion = run_loop
        .split_once("pub(crate) struct PendingActiveBeamCompletion")
        .expect("active BEAM completion carrier remains present")
        .1
        .split_once("impl BeamSlotDriver")
        .expect("completion carrier precedes the slot driver")
        .0;
    assert!(completion.contains("result: OwnedTerm"));
    assert!(completion.contains("post_effect: PostBeamSlotEffect"));
    assert!(!completion.contains("ExitReason"));
    assert!(!completion.contains("result: Term,"));
    assert!(!completion.contains("OffHeapTerm"));

    let prepared = kernel
        .split_once("struct PreparedResidentTerminal")
        .expect("prepared resident terminal remains present")
        .1
        .split_once("enum ResidentExitMode")
        .expect("prepared resident terminal precedes its mode")
        .0;
    assert!(prepared.contains("active_completion: Option<"));
    assert!(prepared.contains("active_reason_replacement: Option<OwnedTerm>"));

    let active = kernel
        .split_once("pub(crate) enum ActiveSelectedExitReason")
        .expect("active selected reason boundary remains present")
        .1
        .split_once("impl ResidentExitMode")
        .expect("active reason boundary precedes resident mode behavior")
        .0;
    assert!(active.contains("Normal"));
    assert!(active.contains("Abnormal(OwnedTerm)"));
    assert!(active.contains("fn from_owned(reason: OwnedTerm)"));
    assert!(active.contains("atom.as_str() == \"normal\""));
    assert!(!active.contains("ResidentSignalRoot"));

    let drive = kernel
        .split_once("pub(crate) fn drive_next_beam<R>")
        .expect("active BEAM drive remains present")
        .1
        .split_once("pub(crate) fn resume_beam_after_autoload")
        .expect("active drive precedes autoload resume")
        .0;
    assert!(drive.contains("advance_claimed_selected_owner_exit("));
    assert!(drive.contains("prepared_terminal: Some(claim.commit_prepared())"));
    assert!(drive.contains("claim.repark_selected("));

    let selection = kernel
        .split_once("pub(crate) fn exit(\n        &mut self,\n        task:")
        .expect("active selected exit remains present")
        .1
        .split_once("pub(crate) fn remove_halted")
        .expect("active selected exit precedes halt removal")
        .0;
    assert!(selection.contains("active_completion = Some(completion)"));
    assert!(selection.contains("active_reason_replacement = replacement"));

    let replacement = kernel
        .split_once("pub(crate) fn replace_reason(&mut self, reason: ExitReason)")
        .expect("selected containment replacement remains present")
        .1
        .split_once("Borrow the exact reason selected")
        .expect("replacement precedes selected reason access")
        .0;
    assert!(replacement.contains("active_reason_replacement = None"));
    assert!(!replacement.contains("active_completion = None"));

    let finish = policy
        .split_once("pub(super) fn finish_prepared_selected_process_immediately(")
        .expect("selected scheduler finisher remains present")
        .1
        .split_once("Drive one bounded FIFO pass")
        .expect("selected finisher precedes the retry drain")
        .0;
    let route_check = finish
        .find("active_completion_preserves_transient_route")
        .expect("active completion classifies transient route ownership");
    let cleanup = finish
        .find("close_owned_ports_with_reason")
        .expect("external cleanup remains before close");
    let take_completion = finish
        .find("take_active_completion")
        .expect("completion is claimed before physical close");
    let physical_close = finish
        .find("finish_prepared_selected_resident_terminal")
        .expect("physical close remains in the selected finisher");
    assert!(route_check < cleanup);
    assert!(cleanup < take_completion && take_completion < physical_close);
    assert!(finish.contains("prepared.was_application_controller()"));

    let settle = run_loop
        .split_once("fn settle_active_beam_completion(")
        .expect("active completion settlement remains present")
        .1
        .split_once("Apply one completed autoload")
        .expect("completion settlement precedes slot helpers")
        .0;
    let post_effect = settle
        .find("match post_effect")
        .expect("post-close settlement applies the retained slot effect");
    let node_override = settle
        .find("pending_node_termination.take()")
        .expect("node termination overrides the active result");
    assert!(post_effect < node_override);
    assert!(run_loop.contains(
        "#[cfg(feature = \"term-heap-kernel-migration\")]\nimpl Scheduler {\n    fn settle_active_beam_completion("
    ));
    assert!(settle.contains("self.route_transient_apply_result(&pid, result)"));
    assert!(settle.contains("self.route_transient_apply_exception("));
    assert!(settle.contains("self.emit_selected_uncaught_error_report(report)"));
    assert!(run_loop.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    fn emit_uncaught_error_report("
    ));
}

#[test]
fn selected_active_exit_arms_wait_instead_of_cleaning_early() {
    let run_loop = include_str!("../src/run_loop/mod.rs");
    let selected = run_loop
        .split_once("if sigq_over_cap")
        .expect("signal-cap active exit remains present")
        .1
        .split_once("Err(other_err)")
        .expect("active terminal arms precede framework faults")
        .0;

    assert_eq!(
        selected
            .matches("PendingActiveBeamCompletion::new(")
            .count(),
        9
    );
    assert_eq!(
        selected
            .matches("ActiveSelectedExitReason::from_owned(")
            .count(),
        5
    );
    assert_eq!(
        selected.matches("ActiveSelectedExitReason::Normal").count(),
        1
    );
    assert!(selected.contains("RunResult::Waiting(erl_pid)"));
    assert!(!selected.contains("from_owned_exit_term"));

    let retry = run_loop
        .split_once("if let Some(completion) = self.drain_pending_selected_owner_exits()")
        .expect("due owner-exit drain can surface an active completion")
        .1
        .split_once("Poll the VM-wide halt cell")
        .expect("due completion returns before ordinary slot dispatch")
        .0;
    assert!(retry.contains("return self.settle_active_beam_completion(completion)"));
    assert!(run_loop.contains("finish_prepared_selected_process_immediately(prepared)"));
    assert!(!run_loop.contains("finish_prepared_selected_process_immediately(prepared, false)"));
}
