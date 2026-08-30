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
