//! Source guards for the selected inet ownership seam.

#[test]
fn canonical_tcp_and_udp_state_machines_remain_present() {
    let tcp = include_str!("../src/tcp.rs");
    assert!(tcp.contains("enum ConnectKernelOpt"));
    assert!(tcp.contains("fn connect_kernel_opts_from_opts"));
    assert!(tcp.contains("apply_connect_kernel_opts(kernel_opts, &socket)?"));
    assert!(tcp.contains("connect_kernel_plan_keeps_last_named_and_every_raw_option_in_order"));

    let udp = include_str!("../src/udp.rs");
    assert!(udp.contains("struct UdpConnectionState"));
    assert!(udp.contains("struct UdpReconnectTransition"));
    assert!(udp.contains("disconnect_datagram_peer"));
    assert!(udp.contains(
        "fn set_connected_peer(resource: &Resource<UdpSocketState>, peer: Option<Endpoint>)"
    ));
    assert!(udp.contains("AF_UNSPEC remains unpublished before transition drop"));
    assert!(udp.contains("addressless inet-driver send"));
}

#[test]
fn selected_trap_adapters_use_destination_scoped_recipes() {
    let source = include_str!("../src/trap.rs");
    let shared = include_str!("../../dreamvm-resources/src/native_trap.rs");
    let selected_async = source
        .split_once("pub fn trap_io<F, T, OffSlot, OffOutput, Build>(")
        .expect("selected async adapter")
        .1;
    let selected_blocking = source
        .split_once("pub fn trap_blocking_build<OP, T, OffSlot, OffOutput, Build>(")
        .expect("selected blocking adapter")
        .1;

    assert!(selected_async.contains("trap_future_resume_with("));
    assert!(selected_blocking.contains("trap_blocking_resume_with("));
    assert!(selected_async.contains("dreamvm_error::resume::return_build"));
    assert!(selected_async.contains("dreamvm_error::resume::return_tuple"));
    assert!(selected_blocking.contains("dreamvm_error::resume::return_build"));
    assert!(source.contains("context.raise_term("));
    assert!(!source.contains("InetResumeRecipe"));
    assert!(!source.contains("InetDeadRecipe"));
    assert!(!selected_async.contains("OffHeapTerm::detach"));
    assert!(!selected_blocking.contains("OffHeapTerm::detach"));
    assert!(!selected_async.contains("ExecutionWord"));
    assert!(!selected_blocking.contains("ExecutionWord"));
    assert!(shared.contains("Poll::Ready(TrapCompletion::Resume(build(data)))"));
    assert!(shared.contains("guard: Option<CancelOnDrop>"));
    assert!(shared.contains("let guard = CancelOnDrop::new(cancel.clone())"));
}

#[test]
fn selected_waiting_routes_cross_with_host_dtos() {
    let tcp = include_str!("../src/tcp.rs");
    assert!(tcp.contains("enum TcpTrapReply"));
    assert!(tcp.contains("build_tcp_trap_reply"));
    assert!(tcp.contains("build_recv_io"));

    let udp = include_str!("../src/udp.rs");
    assert!(udp.contains("enum UdpTrapReply"));
    assert!(udp.contains("build_udp_recv_io"));
    assert!(udp.contains("build_hostent_result"));

    let sctp = include_str!("../src/sctp.rs");
    assert!(sctp.contains("enum SctpTrapReply"));
    assert!(sctp.contains("build_sctp_trap_reply"));
    assert!(sctp.contains("build_sctp_message"));

    let socket = include_str!("../src/socket_nif.rs");
    assert!(socket.contains("enum SocketTrapReply"));
    assert!(!socket.contains("trap_io(async move { result.into_term() })"));
    assert!(!socket.contains("trap_io(async { ok() })"));
}

#[test]
fn selected_getaddrinfo_builds_ordered_maps_only_at_destination() {
    let source = include_str!("../src/net_nif.rs");
    let selected = source
        .split_once("fn build_getaddrinfo(")
        .expect("selected getaddrinfo destination builder")
        .1
        .split_once("fn eai_reason(")
        .expect("selected builder precedes shared EAI mapping")
        .0;

    assert!(source.contains("|join_res, builder| build_getaddrinfo(join_res, builder)"));
    assert!(selected.contains("builder.ordered_atom_map(&["));
    let positions = [
        "(Atom::known(\"addr\"), addr)",
        "(Atom::known(\"family\"), family)",
        "(Atom::known(\"protocol\"), protocol)",
        "(Atom::known(\"socktype\"), socktype)",
    ]
    .map(|entry| selected.find(entry).expect("ordered address-info key"));
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(selected.contains("(Atom::known(\"flowinfo\"), flowinfo)"));
    assert!(selected.contains("(Atom::known(\"scope_id\"), scope_id)"));
    assert!(!selected.contains("OffHeapTerm"));
    assert!(!selected.contains("Term::"));
}

#[test]
fn selected_monitor_queue_owns_identity_and_reason() {
    let source = include_str!("../src/monitor.rs");
    let envelope = source
        .split_once("pub struct InetMonitorDown")
        .expect("selected monitor envelope")
        .1
        .split_once("pub struct InetMonitorRegistry")
        .expect("registry after envelope")
        .0;

    assert!(envelope.contains("pub mref: Ref"));
    assert!(envelope.contains("pub socket: ResourceRef"));
    assert!(envelope.contains("pub reason: OwnedTerm"));
    assert!(!envelope.contains("OffHeapTerm"));
}

#[test]
fn selected_native_publications_use_closed_owned_recipes() {
    let socket = include_str!("../src/socket_nif.rs");
    for required in [
        "OwnedMessageBuildRecipe::SocketRegistry",
        "OwnedMessageBuildRecipe::SocketSelect",
        "same_publication(&queued)",
        "socket_ref_identity(socket_ref)",
    ] {
        assert!(
            socket.contains(required),
            "missing socket publication law: {required}"
        );
    }

    let tcp = include_str!("../src/tcp.rs");
    assert!(tcp.contains("OwnedMessageBuildRecipe::InetAsync"));
    assert!(tcp.contains("InetAsyncResult::Accepted"));
    assert!(tcp.contains("InetAsyncResult::Error"));
}

#[test]
fn selected_controlling_process_retains_one_typed_passive_authority() {
    let provider = include_str!("../src/selected_controlling_process.rs");
    let production = provider
        .split_once("#[cfg(test)]")
        .expect("selected controlling-process unit boundary")
        .0;
    let shared = include_str!("../../dreamvm-resources/src/inet_control.rs");
    let registry = include_str!("../../dreamvm-resources/src/socket_delivery.rs");

    for required in [
        "SelectedInetControlSource",
        "SelectedQuiescedInetControlSource",
        "SelectedPausedInetControlSource",
        "pause_owner_transfer",
        "commit_with_owner",
        "ForwardAndLatchClosed",
        "tcp_closed",
        "udp_closed",
        "inet_async",
        "inet_reply",
    ] {
        assert!(
            production.contains(required)
                || shared.contains(required)
                || registry.contains(required),
            "missing selected controlling-process law: {required}"
        );
    }
    assert!(production.contains("reader.arm(prior_active)"));
    assert!(production.contains("commit_with_owner"));
    assert!(production.contains("if self.restore_on_drop"));
    assert!(production.contains("let quiesced = QuiescedInetControlSource"));
    assert!(
        production
            .find("let quiesced = QuiescedInetControlSource")
            .unwrap()
            < production
                .find("inner.wait_active_reader_quiescent().await")
                .unwrap(),
        "the active-mode restoration guard must exist before reader quiescence can suspend"
    );
    assert!(
        production.find("commit_with_owner").unwrap()
            < production.find("reader.arm(prior_active)").unwrap(),
        "provider and registry owner must commit while passive before reader rearm"
    );
    assert!(!production.contains("OffHeapTerm"));
    assert!(!production.contains("Term::"));
    assert!(!shared.contains("OffHeapTerm"));
    assert!(!shared.contains("Term::"));
}

#[test]
fn selected_controlling_process_is_live_from_lexical_admission_to_final_wait() {
    let provider = include_str!("../src/selected_controlling_process.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let io = include_str!("../../dreamvm-sched/src/io.rs");
    let run_loop = include_str!("../../dreamvm-sched/src/run_loop/mod.rs");
    let drain = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");

    for required in [
        "pub fn admit(",
        "pub fn wait_trap(",
        "SelectedInetControlAck::channel()",
        "TrapCompletion::Resume",
        "return_build",
    ] {
        assert!(
            provider.contains(required),
            "missing provider join: {required}"
        );
    }

    let selected = interp
        .split_once("/// Admit selected classic-inet owner transfer")
        .expect("selected inet intercept")
        .1
        .split_once("/// OTP's `CONTEXT_REDS / 100` cost")
        .expect("selected inet intercept boundary")
        .0;
    for required in [
        "decode_selected_resource_ref",
        "decode_selected_pid",
        "admit_selected_inet_control",
        "SelectedInetControlAck::channel()",
        "selected_inet_control_wait_trap",
        "SelectedInetControlRequested",
    ] {
        assert!(
            selected.contains(required),
            "missing lexical join: {required}"
        );
    }
    assert!(!selected.contains("Term::"));
    assert!(!selected.contains("OffHeapTerm"));

    let producer = run_loop
        .split_once("Err(InterpError::SelectedInetControlRequested { request })")
        .expect("scheduler producer")
        .1
        .split_once("Err(InterpError::Trapped { resume_ip, future })")
        .expect("producer boundary")
        .0;
    let install = producer
        .find("install_pending_trap")
        .expect("final wait install");
    let reject = producer
        .find("install_running_resident_transaction_failure")
        .expect("trap-seat rejection terminal");
    let quiesce = producer
        .find("source.begin_quiesce().await")
        .expect("reader quiescence");
    let send = producer.find("sender.send(").expect("completion admission");
    let notify = producer
        .find("notify.notify_one()")
        .expect("scheduler wake");
    assert!(producer.contains("if !active_kernel.install_pending_trap"));
    assert!(install < reject && reject < quiesce && quiesce < send && send < notify);
    assert!(producer[..quiesce].contains("drop(source)"));
    assert!(producer[..quiesce].contains("drop(ack)"));
    assert!(producer.contains("drop(source)"));
    assert!(producer.contains("ack.complete("));
    assert!(io.contains("inet_control_tx: CrossSchedSender<SelectedInetControlQuiesced>"));

    let stage = drain
        .find("stage_selected_inet_control_quiescence")
        .unwrap();
    let barrier = drain
        .find("begin_selected_inet_control_delivery_barrier")
        .unwrap();
    let settle = drain
        .find("settle_selected_inet_control_quiescence")
        .unwrap();
    assert!(stage < barrier && barrier < settle);
    assert!(drain.contains("needs_followup_pass"));
    assert!(drain.contains("allows_settlement"));
}

#[test]
fn trap_seat_rejection_precedes_every_inet_control_effect() {
    let run_loop = include_str!("../../dreamvm-sched/src/run_loop/mod.rs");
    let producer = run_loop
        .split_once("Err(InterpError::SelectedInetControlRequested { request })")
        .expect("scheduler producer")
        .1
        .split_once("Err(InterpError::Trapped { resume_ip, future })")
        .expect("producer boundary")
        .0;
    let rejection = producer
        .split_once("if !active_kernel.install_pending_trap(&erl_pid, final_trap)")
        .expect("fallible final trap install")
        .1
        .split_once("} else {")
        .expect("trap-seat rejection branch")
        .0;

    for required in [
        "drop(source)",
        "drop(ack)",
        "install_running_resident_transaction_failure",
        "ProcessStatus::Runnable",
        "RunResult::Yielded",
    ] {
        assert!(
            rejection.contains(required),
            "missing trap-seat rejection action: {required}"
        );
    }
    for forbidden in [
        "begin_quiesce",
        "sender.send",
        "notify.notify_one",
        "RunResult::Waiting",
    ] {
        assert!(
            !rejection.contains(forbidden),
            "trap-seat rejection may not publish an effect: {forbidden}"
        );
    }
}

#[test]
fn selected_controlling_process_cfg_closes_the_raw_mailbox_sweep() {
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let helper = interp.find("fn flush_mailbox_matching<D>").unwrap();
    let helper_cfg = interp[..helper]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("raw mailbox helper cfg");
    assert!(helper - helper_cfg < 100);

    let raw = interp
        .find("In the default composition, intercept `gen_tcp:controlling_process/2`")
        .expect("legacy inet intercept docs");
    let raw_fn = interp[raw..]
        .find("fn try_intercept_inet_controlling_process(")
        .map(|offset| raw + offset)
        .expect("legacy inet intercept");
    let raw_cfg = interp[..raw_fn]
        .rfind("#[cfg(not(feature = \"term-heap-kernel-migration\"))]")
        .expect("legacy inet cfg");
    assert!(raw_fn - raw_cfg < 100);
}

#[test]
fn selected_controlling_process_preserves_loaded_wrapper_semantics() {
    let provider = include_str!("../src/selected_controlling_process.rs");
    let shared = include_str!("../../dreamvm-resources/src/inet_control.rs");
    let interp = include_str!("../../dreamvm-interp/src/lib.rs");
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");
    let run_loop = include_str!("../../dreamvm-sched/src/run_loop/drain.rs");
    let tcp = include_str!("../src/tcp.rs");
    let udp = include_str!("../src/udp.rs");
    let sctp = include_str!("../src/sctp.rs");

    let lookup_tcp = provider.find("crate::tcp::lookup_socket").unwrap();
    let lookup_listener = provider.find("crate::tcp::lookup_listener").unwrap();
    let lookup_udp = provider.find("crate::udp::lookup_udp").unwrap();
    assert!(lookup_tcp < lookup_listener && lookup_listener < lookup_udp);
    assert!(provider.contains("return SelectedInetControlAdmission::FallThrough"));
    assert!(provider.contains("tuple_tag_is(message, 5, \"sctp\")"));
    assert!(shared.contains("ForwardAndLatchClosed"));

    let selected = interp
        .split_once("/// Admit selected classic-inet owner transfer")
        .expect("selected inet intercept")
        .1
        .split_once("/// OTP's `CONTEXT_REDS / 100` cost")
        .expect("selected inet intercept boundary")
        .0;
    assert!(selected.contains("Err(()) => return None"));
    let fallthrough = selected
        .find("dreamvm_bif_inet::SelectedInetControlAdmission::FallThrough")
        .expect("loaded-wrapper fallthrough classification");
    let completion = selected
        .find("SelectedInetControlAck::channel()")
        .expect("selected completion allocation");
    assert!(selected[..fallthrough].contains("if matches!("));
    assert!(selected[fallthrough..completion].contains("return None"));
    assert!(!selected.contains("request_bif_badarg_materialization"));

    let closed = kernel
        .split_once("Ok(Ok(Preparation::Empty))")
        .expect("mailbox empty terminal")
        .1
        .split_once("Ok(Ok(Preparation::Advanced))")
        .expect("mailbox advance terminal")
        .0;
    assert!(closed.contains("if pending.saw_tcp_closed"));
    assert!(closed.contains("pending.source.finish_passive"));
    assert!(kernel.contains("pending.saw_tcp_closed |= saw_tcp_closed"));
    assert!(!run_loop.contains("ForwardAndFinishPassive"));

    for source in [tcp, udp, sctp] {
        let bif = source
            .find("controlling_process\", arity = 2")
            .expect("legacy controlling-process BIF");
        let cfg = source[..bif]
            .rfind("#[cfg(any(test, not(feature = \"term-heap-kernel-migration\")))]")
            .expect("legacy controlling-process cfg");
        assert!(bif - cfg < 160);
    }
    let helper = udp.find("pub(crate) fn udp_controlling_process").unwrap();
    let helper_cfg = udp[..helper]
        .rfind("#[cfg(any(test, not(feature = \"term-heap-kernel-migration\")))]")
        .expect("legacy UDP/SCTP owner helper cfg");
    assert!(helper - helper_cfg < 100);
}

#[test]
fn selected_controlling_process_traces_receive_before_forward_send() {
    let kernel = include_str!("../../dreamvm-sched/src/process_kernel.rs");
    let driver = kernel
        .split_once("pub(crate) fn drive_running_selected_inet_control")
        .expect("selected inet mailbox driver")
        .1
        .split_once("/// Restore the exact final inet wait")
        .expect("selected inet mailbox driver boundary")
        .0;
    let prepare_receive = driver
        .find("prepare_selected_receive_event")
        .expect("selected RECEIVE preparation");
    let after_prepare = &driver[prepare_receive..];
    let commit_receive = prepare_receive
        + after_prepare
            .find("commit_prepared_resident_signal_delivery")
            .expect("selected RECEIVE commit");
    let remove = driver
        .find("commit_exact_current_inet_control_forward")
        .expect("exact old-owner removal");
    let send = driver
        .find("PendingResidentSend::inet_control_owned")
        .expect("selected SEND continuation");
    assert!(prepare_receive < commit_receive && commit_receive < remove && remove < send);
}

#[test]
fn selected_inet_forward_carrier_keeps_the_removal_proof_opaque_and_owned() {
    let process_facade = include_str!("../../dreamvm-process/src/lib.rs");
    let task = include_str!("../../dreamvm-sched/src/task.rs");
    let export = process_facade
        .find("PreparedResidentInetControlForward")
        .expect("selected inet removal proof facade");
    let cfg = process_facade[..export]
        .rfind("#[cfg(feature = \"term-heap-kernel-migration\")]")
        .expect("selected inet removal proof cfg");
    assert!(export - cfg < 250);

    let carrier = task
        .split_once("pub(crate) struct PendingResidentInetControlForward")
        .expect("selected inet forward carrier")
        .1
        .split_once("/// Postcommit native-fiber outcome")
        .expect("selected inet forward carrier boundary")
        .0;
    assert!(carrier.contains("dreamvm_process::PreparedResidentInetControlForward"));
    assert!(carrier.contains("message: dreamvm_term::OwnedTerm"));
    assert!(carrier.contains("trace: Option<PendingResidentReceiveTrace>"));
    assert!(!carrier.contains("OffHeapTerm"));
    assert!(!carrier.contains("message: dreamvm_term::Term"));
}
