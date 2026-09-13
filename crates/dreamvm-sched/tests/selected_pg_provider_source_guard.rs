//! Source and real-oracle laws for the installed selected `pg` provider.

fn rust_item<'source>(source: &'source str, marker: &str) -> &'source str {
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing Rust item: {marker}"));
    let body = source[start..]
        .find('{')
        .map(|offset| start + offset)
        .unwrap_or_else(|| panic!("missing Rust item body: {marker}"));
    let mut depth = 0usize;
    for (offset, byte) in source[body..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth = depth
                    .checked_sub(1)
                    .unwrap_or_else(|| panic!("unbalanced Rust item: {marker}"));
                if depth == 0 {
                    return &source[start..=body + offset];
                }
            }
            _ => {}
        }
    }
    panic!("unterminated Rust item: {marker}")
}

#[test]
fn selected_provider_overrides_only_the_external_host_arities() {
    let selected = include_str!("../../dreamvm-bif-pg/src/selected.rs");
    assert_eq!(selected.matches("module = \"pg\"").count(), 8);
    for (name, arity, function) in [
        ("join", 3, "fn bif_pg_join_selected"),
        ("leave", 3, "fn bif_pg_leave_selected"),
        ("monitor_scope", 1, "fn bif_pg_monitor_scope_selected"),
        ("monitor", 2, "fn bif_pg_monitor_selected"),
        ("demonitor", 2, "fn bif_pg_demonitor_selected"),
        ("get_members", 2, "fn bif_pg_get_members_selected"),
        (
            "get_local_members",
            2,
            "fn bif_pg_get_local_members_selected",
        ),
        ("which_groups", 1, "fn bif_pg_which_groups_selected"),
    ] {
        let registration = format!("name = \"{name}\",");
        let arity = format!("arity = {arity},");
        let body = rust_item(selected, function);
        let prefix = &selected[..selected.find(function).expect("registered function")];
        let attribute = &prefix[prefix.rfind("#[bif").expect("BIF registration")..];
        assert!(attribute.contains(&registration), "missing {registration}");
        assert!(attribute.contains(&arity), "missing {arity}");
        assert!(body.contains("NativeOutcome<'call>"));
    }

    for wrapper in ["join", "leave", "monitor_scope", "monitor", "demonitor"] {
        assert_eq!(
            selected.matches(&format!("name = \"{wrapper}\"")).count(),
            1,
            "the selected provider must not replace pg.beam's convenience wrapper"
        );
    }
}

#[test]
fn absent_service_falls_through_before_argument_access_or_effect_selection() {
    let selected = include_str!("../../dreamvm-bif-pg/src/selected.rs");
    for function in [
        "fn bif_pg_join_selected",
        "fn bif_pg_leave_selected",
        "fn bif_pg_monitor_scope_selected",
        "fn bif_pg_monitor_selected",
        "fn bif_pg_demonitor_selected",
        "fn bif_pg_get_members_common",
        "fn bif_pg_which_groups_selected",
    ] {
        let body = rust_item(selected, function);
        let service = body
            .find("let Some(service) = current_service()")
            .expect("service gate");
        let fallback = body
            .find("return NativeOutcome::NotHandled")
            .expect("bytecode fallback");
        let argument = [
            body.find("required_scope"),
            body.find("selected_pids"),
            body.find("required_reference"),
            body.find("selected_pg_trap"),
        ]
        .into_iter()
        .flatten()
        .min()
        .expect("the provider eventually reads or admits an argument");
        assert!(service < fallback && fallback < argument, "{function}");
    }
}

#[test]
fn group_detachment_and_host_admission_follow_the_durable_trap() {
    let kernel = include_str!("../src/process_kernel.rs");
    let prepare = rust_item(kernel, "fn prepare_running_selected_process_bif_effect(");
    let pg = prepare
        .find("SelectedProcessBifEffect::PgHost")
        .expect("PG effect arm");
    let inventory = prepare[pg..]
        .find("with_running_root_inventory")
        .map(|offset| pg + offset)
        .expect("complete running inventory");
    let detach = prepare[inventory..]
        .find("detach_direct_process_bif_argument")
        .map(|offset| inventory + offset)
        .expect("arbitrary group detachment");
    let retained = prepare[detach..]
        .find("pg_request: Some((producer, group))")
        .map(|offset| detach + offset)
        .expect("prepared host request");
    assert!(pg < inventory && inventory < detach && detach < retained);

    let run_loop = include_str!("../src/run_loop/mod.rs");
    let arm = run_loop
        .find("task.interp.arm_direct_process_bif_trap(call)")
        .expect("exact continuation arm");
    let seat = run_loop[arm..]
        .find("install_pending_direct_process_bif_trap(&erl_pid, future)")
        .map(|offset| arm + offset)
        .expect("recoverable future seat");
    let publish = run_loop[seat..]
        .find("commit_running_selected_process_bif_effect(publication)")
        .map(|offset| seat + offset)
        .expect("post-trap effect publication");
    assert!(arm < seat && seat < publish);
    let refusal = &run_loop[seat..publish];
    let abort = refusal
        .find("abort_parked_direct_process_bif_trap()")
        .expect("paired continuation abort");
    let contained_drop = refusal[abort..]
        .find("AssertUnwindSafe(|| drop(future))")
        .map(|offset| abort + offset)
        .expect("contained future retirement");
    let failure = refusal[contained_drop..]
        .find("install_running_resident_transaction_failure")
        .map(|offset| contained_drop + offset)
        .expect("defined transaction failure");
    assert!(abort < contained_drop && contained_drop < failure);

    let commit = rust_item(kernel, "fn commit_prepared_selected_process_bif_effect(");
    assert!(commit.contains("producer.publish(group)?"));
}

#[test]
fn notifications_restore_fifo_and_demonitor_flushes_before_return_publication() {
    let selected = include_str!("../../dreamvm-bif-pg/src/selected.rs");
    let execute = rust_item(selected, "    async fn execute(");
    let unsubscribe = execute
        .find("handle.demonitor_in")
        .expect("host unsubscribe");
    let flush = execute[unsubscribe..]
        .find("flush_notifications(&reference)")
        .map(|offset| unsubscribe + offset)
        .expect("queued host-event flush");
    let terminal = execute[flush..]
        .find("PgResumeTerminal::Demonitor(reference)")
        .map(|offset| flush + offset)
        .expect("demonitor terminal");
    assert!(unsubscribe < flush && flush < terminal);

    let event_flush = rust_item(selected, "    fn flush_notifications(");
    assert!(event_flush.contains("events.receiver.drain()"));
    assert!(event_flush.contains("events.source.retain"));
    assert!(event_flush.contains(".restored\n            .retain"));

    let drain = include_str!("../src/run_loop/drain.rs");
    let delivery = rust_item(drain, "    fn deliver_selected_pg_notifications(");
    assert_eq!(delivery.matches("restore_pg_notification").count(), 2);
    assert!(delivery.contains("publish_selected_message_build_plan"));

    let kernel = include_str!("../src/process_kernel.rs");
    let resume = rust_item(kernel, "fn install_parked_trap_return_with_pg_flush(");
    let prepare_flush = resume
        .find("prepare_resident_message_flush")
        .expect("preclassified mailbox removal");
    let build = resume
        .find("prepare_term_build")
        .expect("destination result build");
    let commit_flush = resume
        .find("commit_resident_message_flush")
        .expect("allocation-free flush commit");
    let publish = resume
        .find("publish_parked_trap_return_build(built)")
        .expect("result publication");
    assert!(prepare_flush < build && build < commit_flush && commit_flush < publish);
}

#[test]
fn process_exit_and_preboot_install_keep_one_exact_vm_owner() {
    let selected = include_str!("../../dreamvm-bif-pg/src/selected.rs");
    let cleanup = rust_item(selected, "    fn cleanup_process(");
    let subscriber = cleanup
        .find("handle.subscriber_down")
        .expect("subscriber cleanup");
    let member = cleanup
        .find("handle.member_down")
        .expect("membership cleanup");
    assert!(subscriber < member);

    let services = include_str!("../../dreamvm-resources/src/vm_services.rs");
    assert!(services.contains("pg: OnceLock<PgServiceSlot>"));

    let daemon = include_str!("../../dreamvm-cli/src/daemon_cmd.rs");
    let static_start = rust_item(daemon, "async fn start_static_configured_distribution(");
    let static_identity = static_start
        .find("seed_node_creation")
        .expect("static creation publication");
    let static_install = static_start
        .find("install_selected_pg_runtime")
        .expect("static PG install");
    assert!(static_identity < static_install);

    let dynamic_start = rust_item(daemon, "async fn start_dynamic_remsh_distribution(");
    let adoption = dynamic_start
        .find("node.connect(&target_name).await")
        .expect("dynamic identity adoption");
    let dynamic_identity = dynamic_start
        .find("seed_node_creation")
        .expect("dynamic creation publication");
    let dynamic_install = dynamic_start
        .find("install_selected_pg_runtime")
        .expect("dynamic PG install");
    assert!(adoption < dynamic_identity && dynamic_identity < dynamic_install);

    let run = rust_item(daemon, "async fn run_node(");
    let selected_static = run
        .find("start_static_configured_distribution(&mut scheduler")
        .expect("selected static preboot start");
    let selected_dynamic = run
        .find("start_dynamic_remsh_distribution(")
        .expect("selected remsh preboot start");
    let boot = run.find("run_boot_script(").expect("BEAM boot");
    assert!(selected_static < boot && selected_dynamic < boot);
    assert!(run.contains(
        "#[cfg(not(feature = \"term-heap-kernel-migration\"))]\n    let mut distribution"
    ));
}

#[test]
fn real_pg_beam_demonitor_differential_remains_pinned() {
    let oracle = include_str!("../../dreamvm-cli/tests/dream_pg_demonitor_flush_diff.rs");
    for required in [
        "{ok, _} = pg:start_link(test_scope)",
        "pg:monitor_scope(test_scope)",
        "pg:demonitor(test_scope, Ref)",
        "run_both(&otp_root, &script)",
        "join_after_demonitor=flushed",
        "leave_after_demonitor=flushed",
        "assert_eq!(\n            dream_line, otp_line",
    ] {
        assert!(
            oracle.contains(required),
            "missing real PG oracle law: {required}"
        );
    }
}
