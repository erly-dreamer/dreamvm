//! Structural contract for the selected native-fiber `exit/2` transaction.

fn between<'source>(source: &'source str, start: &str, end: &str) -> &'source str {
    let start = source.find(start).expect("guard start marker");
    let tail = &source[start..];
    let end = tail.find(end).expect("guard end marker");
    &tail[..end]
}

#[test]
fn selected_fiber_exit_enters_one_move_only_task_holder() {
    let channel = include_str!("../../dreamvm-fiber/src/channel.rs");
    let desire = between(channel, "Exit {", "Monitor {");
    assert!(desire.contains("reason: SelectedEncodeRecipe"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let ingress = between(
        drain,
        "Desire::Exit { target, reason } => {",
        "Desire::Monitor { target, ref_ } => {",
    );
    assert!(ingress.contains("PendingResidentFiberExit::new(target, reason)"));
    assert!(ingress.contains("PendingResidentMaterialization::FiberExit(pending)"));
    let selected = between(
        ingress,
        "#[cfg(feature = \"term-heap-kernel-migration\")]",
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]",
    );
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains("apply_process_exit"));

    let task = include_str!("../src/task.rs");
    let holder = between(
        task,
        "pub(crate) enum PendingResidentFiberExit {",
        "/// Stable selected exit destination",
    );
    assert!(holder.contains("PendingNativeResidentSendSource"));
    assert!(holder.contains("ResidentSendSources"));
    assert!(holder.contains("PendingResidentSeqTraceSend"));
    for banned in [
        "Term,",
        "OffHeapTerm",
        "ExecutionWord",
        "ProcessTermContext",
    ] {
        assert!(!holder.contains(banned), "holder retained {banned}");
    }
}

#[test]
fn selected_fiber_exit_prepares_every_source_before_publication() {
    let kernel = include_str!("../src/process_kernel.rs");
    let body = between(
        kernel,
        "pub(crate) fn settle_running_selected_fiber_exit(",
        "/// Build and arm one selected native-fiber timer",
    );
    let local_route = body
        .find("prepare_resident_delivery_route(&target)")
        .unwrap();
    let remote_admission = body.find("prepare_owned_dist_exit(").unwrap();
    let build = body.find("build_running_native_send_source(").unwrap();
    let sources = body
        .find("inventory.prepare_owned_resident_send_sources(")
        .unwrap();
    assert!(local_route < build && remote_admission < build && build < sources);
    assert!(body.contains("ordinary_trace_count") == false);
    assert!(body.contains(
        "term_lease,\n                            source,\n                            0,"
    ));
    assert!(body.contains("RunningResidentFiberExitSettlement::Retry"));
    assert!(body.contains("PendingResidentFiberExit::Prepared"));

    let seq_prepare = body.find("prepare_selected_send_event(").unwrap();
    let exit_recipe = body.find("into_exit_signal_with_storage(").unwrap();
    let signal_prepare = body.find("prepare_signal_recipe_recover(recipe)").unwrap();
    let seq_commit = body.find("if let Some(event) = seq_trace {").unwrap();
    let payload_commit = body.rfind("match payload {").unwrap();
    assert!(sources < seq_prepare && seq_prepare < exit_recipe);
    assert!(exit_recipe < signal_prepare && signal_prepare < seq_commit);
    assert!(seq_commit < payload_commit);
}

#[test]
fn selected_exit_signal_and_remote_wire_retain_the_exact_token() {
    let inbox = include_str!("../../dreamvm-process/src/inbox.rs");
    let exit = between(
        inbox,
        "pub fn into_exit_signal_with_storage(",
        "/// Bind this source to one process-alias signal recipe",
    );
    assert!(exit.contains("Some(\"normal\") => ResidentSignalExitKind::Normal"));
    assert!(exit.contains("Some(\"kill\") => ResidentSignalExitKind::Kill"));
    assert!(exit.contains("normal_kills"));
    assert!(exit.contains("roots.push(label)"));

    let table = include_str!("../../dreamvm-process/src/table.rs");
    let commit = between(
        table,
        "pub fn commit_owned_dist_exit(",
        "pub fn queue_dist_spawn_request(",
    );
    assert!(commit.contains("let (reason, trace_token) = payload.into_owned_parts()"));
    assert!(commit.contains("trace_token,"));

    let driver = include_str!("../../dreamvm-node/src/driver.rs");
    let flush = between(
        driver,
        "pub(crate) async fn flush_dist_exits(",
        "async fn flush_pending_dist_relationship_noprocs",
    );
    assert!(flush.contains("send_exit2_owned_with_token"));
    assert!(flush.contains("send_exit2_alias_owned_with_token"));

    let client = include_str!("../../dreamvm-distribution/src/client.rs");
    let pid = between(
        client,
        "pub async fn send_exit2_preencoded(",
        "pub async fn send_exit2_alias(",
    );
    let alias = between(
        client,
        "pub async fn send_exit2_alias_preencoded(",
        "pub async fn send_unlink(",
    );
    assert!(pid.contains("trace_token"));
    assert!(alias.contains("trace_token,"));
}

#[test]
fn selected_exit_keeps_self_and_real_beam_semantics_pinned() {
    let kernel = include_str!("../src/process_kernel.rs");
    let body = between(
        kernel,
        "pub(crate) fn settle_running_selected_fiber_exit(",
        "/// Build and arm one selected native-fiber timer",
    );
    assert!(body.contains("target == sender"));
    assert!(body.contains("FiberDeliver::EffectRemoteUnsupported"));
    assert!(body.contains("FiberDeliver::EffectDone"));

    let evidence = include_str!("fiber_effects.rs");
    for test in [
        "fiber_exit_queues_exact_reason_and_ignores_absent_pid",
        "fatal_fiber_self_exit_does_not_resume_the_body",
        "trapping_fiber_self_exit_returns_and_delivers_exit",
        "fiber_remote_lifecycle_effects_require_distribution",
    ] {
        assert!(evidence.contains(test), "missing runtime evidence {test}");
    }
    let fixture = include_str!("../../dreamvm-test-fixtures/sources/node_eval_probe.erl");
    assert!(fixture.contains("shutdown_master()"));
    assert!(fixture.contains("{'EXIT', _From, shutdown}"));
    assert!(fixture.contains("shutdown_received"));
}
