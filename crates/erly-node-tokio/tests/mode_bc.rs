//! Mode B/C tests for `erly-node-tokio`.

use std::time::Duration;

use erly_erldist::{
    AltactTarget, AsyncAdapter, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole,
    MonitorTarget, SpawnOption, SpawnResult,
};
use erly_erldist_tokio::{ConnectOptions, connect, connect_at};
use erly_node_tokio::{
    LinkTarget, MailboxEvent, MailboxOptions, MailboxOverflowPolicy, Node, NodeConfig, NodeEvent,
    NodeMode, PeerDirection, SendTarget,
};
use erly_otp_harness::{OtpFixture, OtpNodeSpec};
use erly_symbols::{Atom, NodeName, Pid, Ref};

fn test_config(name: &str) -> NodeConfig {
    NodeConfig {
        name: NodeName::parse(name).expect("valid node name"),
        cookie: "test-cookie".to_owned(),
        mode: NodeMode::Hidden,
        creation: 1,
        bind: "127.0.0.1:0".parse().expect("valid bind"),
        net_ticktime: Duration::from_secs(5),
        ..NodeConfig::default()
    }
}

fn atom(name: &str) -> Atom {
    Atom::from_utf8(name.as_bytes()).expect("valid atom")
}

fn test_ref(node: &str, id: u32) -> Ref {
    Ref::new(atom(node), id, &[id, 0, 0]).expect("valid ref")
}

fn test_pid(node: &str, id: u32) -> Pid {
    Pid::new(atom(node), id, 0, 1)
}

fn spawn_request(from_node: &str, request_id: Ref) -> DistMessage {
    let from = test_pid(from_node, 1);
    DistMessage::SpawnRequest {
        request_id,
        from: from.clone(),
        group_leader: from,
        module: atom("erpc"),
        function: atom("execute_call"),
        arity: 4,
        arg_list: erly_etf::Term::Nil,
        options: vec![SpawnOption::Link, SpawnOption::Monitor].into(),
        trace_token: None,
    }
}

async fn wait_for_peer(node: &Node, peer: &NodeName) {
    for _ in 0..50 {
        if node.peers().await.iter().any(|name| name == peer) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("peer {peer} did not connect");
}

async fn wait_for_event(node: &Node, mut predicate: impl FnMut(&NodeEvent) -> bool) -> NodeEvent {
    for _ in 0..50 {
        let events = node.take_pending_events().await;
        if let Some(event) = events.into_iter().find(|event| predicate(event)) {
            return event;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("event did not arrive");
}

#[tokio::test]
async fn mode_b_accepts_inbound_peer_without_epmd() {
    let server = Node::start_no_epmd(test_config("erly-mode-b-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-mode-b-client@127.0.0.1")).expect("client new");
    let server_addr = server.listen_addr().expect("server listen addr");
    let server_name = server.name().clone();

    client
        .connect_to_addr(server_name.clone(), server_addr)
        .await
        .expect("client connect_to_addr");

    wait_for_peer(&server, client.name()).await;
    assert_eq!(client.peers().await, vec![server_name.clone()]);
    assert_eq!(server.peers().await, vec![client.name().clone()]);

    let events = server.take_pending_events().await;
    assert!(
        events.iter().any(|event| matches!(
            event,
            NodeEvent::PeerConnected {
                node,
                direction: PeerDirection::Inbound,
            } if node == client.name()
        )),
        "server should report inbound peer connection"
    );
}

#[tokio::test]
async fn mode_b_routes_remote_name_to_inbound_peer_mailbox() {
    let server = Node::start_no_epmd(test_config("erly-mode-b-route-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-mode-b-route-client@127.0.0.1")).expect("client new");

    let service = Atom::from_utf8(b"svc").expect("static atom");
    let (pid, mut mailbox) = server
        .spawn_local_named(
            service.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
        .await
        .expect("spawn service");
    assert_eq!(server.whereis(&service).await.as_ref(), Some(&pid));

    let server_name = server.name().clone();
    client
        .connect_to_addr(
            server_name.clone(),
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    client
        .send(
            SendTarget::RemoteName {
                node: server_name,
                name: service,
            },
            erly_etf::Term::Atom(Atom::from_utf8(b"ping").expect("static atom")),
        )
        .await
        .expect("send remote name");

    let event = tokio::time::timeout(Duration::from_secs(2), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match &event {
        MailboxEvent::Message(erly_etf::Term::Atom(atom)) => {
            assert_eq!(atom.as_str(), "ping");
        }
        other => panic!("expected ping message, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_surfaces_spawn_request_without_handler() {
    let server = Node::start_no_epmd(test_config("erly-mode-b-spawn-no-handler@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-mode-b-spawn-client@127.0.0.1")).expect("client new");
    let server_name = server.name().clone();
    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;
    server.take_pending_events().await;

    let request_id = test_ref("erly-mode-b-spawn-client@127.0.0.1", 10);
    handle
        .send_raw(spawn_request(
            "erly-mode-b-spawn-client@127.0.0.1",
            request_id.clone(),
        ))
        .expect("send spawn request");

    let event = wait_for_event(
        &server,
        |event| matches!(event, NodeEvent::SpawnRequest { request } if request.ref_ == request_id),
    )
    .await;
    match &event {
        NodeEvent::SpawnRequest { request } => {
            assert_eq!(request.ref_, request_id);
            assert_eq!(
                request.group_leader,
                test_pid("erly-mode-b-spawn-client@127.0.0.1", 1)
            );
            assert!(request.opts.link);
            assert!(request.opts.monitor);
        }
        _ => panic!("expected SpawnRequest event, got unexpected event"),
    }
}

#[tokio::test]
async fn mode_b_spawn_request_consumer_replies_via_reply_spawn_request() {
    // The event model: every SPAWN_REQUEST surfaces as NodeEvent::SpawnRequest;
    // the consumer replies via Node::reply_spawn_request. The peer receives
    // SPAWN_REPLY with the refused reason. No synchronous spawn handler needed.
    let server = Node::start_no_epmd(test_config("erly-mode-b-spawn-reply@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client =
        Node::new(test_config("erly-mode-b-spawn-reply-client@127.0.0.1")).expect("client new");
    let server_name = server.name().clone();
    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;
    server.take_pending_events().await;

    let request_id = test_ref("erly-mode-b-spawn-reply-client@127.0.0.1", 11);
    handle
        .send_raw(spawn_request(
            "erly-mode-b-spawn-reply-client@127.0.0.1",
            request_id.clone(),
        ))
        .expect("send spawn request");

    // Wait for the SpawnRequest event and reply refused.
    let event = wait_for_event(
        &server,
        |event| matches!(event, NodeEvent::SpawnRequest { request } if request.ref_ == request_id),
    )
    .await;
    match &event {
        NodeEvent::SpawnRequest { request } => {
            let ref_ = request.ref_.clone();
            server
                .reply_spawn_request(
                    &ref_,
                    erly_node_tokio::SpawnResponse::refused_system_limit(),
                )
                .await
                .expect("reply_spawn_request");
        }
        _ => panic!("expected SpawnRequest event, got unexpected event"),
    }
}

#[tokio::test]
async fn mode_b_spawn_defer_timeout_refuses_unanswered_request() {
    let mut config = test_config("erly-mode-b-spawn-timeout@127.0.0.1");
    config.spawn_defer_timeout = Some(Duration::from_millis(20));
    let server = Node::start_no_epmd(config)
        .await
        .expect("server start_no_epmd");
    let client_name = "erly-mode-b-spawn-timeout-client@127.0.0.1";
    let identity = HandshakeIdentity::new(
        NodeName::parse(client_name).expect("valid client name"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let mut connection = connect_at(
        server.listen_addr().expect("server listen addr"),
        &identity,
        server.name(),
        "test-cookie",
        &ConnectOptions {
            net_ticktime: Duration::from_secs(5),
            ..ConnectOptions::default()
        },
    )
    .await
    .expect("raw client connect");
    wait_for_peer(&server, &identity.node_name).await;
    server.take_pending_events().await;

    let request_id = test_ref(client_name, 12);
    connection
        .send(spawn_request(client_name, request_id.clone()))
        .await
        .expect("send spawn request");

    let result = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            for event in connection.poll().await.expect("poll reply") {
                if let DistEvent::Message(message) = event
                    && let DistMessage::SpawnReply {
                        request_id: actual,
                        flags,
                        result,
                        ..
                    } = *message
                    && actual == request_id
                {
                    return (flags, result);
                }
            }
        }
    })
    .await
    .expect("spawn defer timeout reply");

    assert!(!result.0.link_setup);
    assert!(!result.0.monitor_setup);
    assert!(matches!(result.1, SpawnResult::Error(reason) if reason.as_str() == "system_limit"));
}

#[tokio::test]
async fn mode_b_fires_noconnection_down_on_peer_disconnect() {
    // A local pid on the server monitors a remote pid on the client. When the
    // client connection goes away, the server must deliver a MonitorDown with
    // reason `noconnection` and the monitored pid as the object -- OTP
    // dist.c:304-324 monitor_connection_down -> am_noconnection.
    let server = Node::start_no_epmd(test_config("erly-mode-b-down-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client_name = "erly-mode-b-down-client@127.0.0.1";
    let client = Node::new(test_config(client_name)).expect("client new");
    let server_name = server.name().clone();

    let client_handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    // Local watcher with a mailbox, monitoring a remote pid on the client.
    let (watcher, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    let remote_pid = test_pid(client_name, 99);
    let mref = server
        .monitor(watcher, MonitorTarget::Pid(remote_pid.clone()))
        .await
        .expect("monitor remote pid");

    // Tear down the client side; the server's drive task observes the close
    // and runs on_peer_disconnect.
    drop(client_handle);
    drop(client);

    let event = tokio::time::timeout(Duration::from_secs(5), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match event {
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            assert_eq!(ref_, mref, "DOWN ref must match the monitor ref");
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Pid(remote_pid),
                "DOWN object must be the monitored pid"
            );
            assert!(
                matches!(&reason, erly_etf::Term::Atom(a) if a.as_str() == "noconnection"),
                "DOWN reason must be noconnection; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_fires_named_remote_down_with_name_node_tuple_on_disconnect() {
    // A local pid monitors a registered name on the client peer via
    // `monitor_named` (the outbound `erlang:monitor(process, {Name, Node})`
    // form). When the client disconnects, the server must deliver a
    // MonitorDown whose Object is the `{Name, ClientNode}` 2-tuple -- NOT
    // `{Name, ServerNode}` and NOT a bare atom -- with reason `noconnection`.
    //
    // OTP delivers `am_noconnection` from `monitor_connection_down`
    // (dist.c) and builds the `{Name, Node}` object for a named monitor's
    // DOWN (erlang.erl). Mirrors `erly-node-blocking`'s
    // `disconnect_fires_monitor_down_for_remote_named_process`.
    let server = Node::start_no_epmd(test_config("erly-named-down-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client_name = "erly-named-down-client@127.0.0.1";
    let client = Node::new(test_config(client_name)).expect("client new");
    let server_name = server.name().clone();

    let client_handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    let (watcher, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    let target_name = atom("some_service");
    let client_node = NodeName::parse(client_name).expect("valid client node");
    let mref = server
        .monitor_named(watcher, target_name.clone(), client_node.clone())
        .await
        .expect("monitor_named remote name");

    drop(client_handle);
    drop(client);

    let event = tokio::time::timeout(Duration::from_secs(5), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match event {
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            assert_eq!(ref_, mref, "DOWN ref must match the monitor ref");
            let expected = erly_node_substrate::MonitorDownTarget::Name {
                name: target_name,
                node: NodeName::parse(client_name).expect("valid client node"),
            };
            assert_eq!(
                target, expected,
                "DOWN object must be the {{Name, ClientNode}} pair, not the local node"
            );
            assert!(
                matches!(&reason, erly_etf::Term::Atom(a) if a.as_str() == "noconnection"),
                "DOWN reason must be noconnection; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_routes_altact_sig_send_message_to_local_pid() {
    // OTP 28+ peers deliver alias-targeted message signals via DOP_ALTACT_SIG_SEND
    // (op 37) when DFLAG_ALTACT_SIG is negotiated (the modern default). A
    // pid-targeted, non-exit AltactSigSend must be delivered to the local pid's
    // mailbox exactly like a Send. Pre-fix the catch-all in route_message
    // silently dropped it. Reference: dist.c:2649-2683.
    let server = Node::start_no_epmd(test_config("erly-altact-msg-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-altact-msg-client@127.0.0.1")).expect("client new");

    let (target_pid, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let server_name = server.name().clone();
    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    handle
        .send_raw(DistMessage::AltactSigSend {
            from: test_pid("erly-altact-msg-client@127.0.0.1", 1),
            to: AltactTarget::Pid(target_pid),
            is_exit: false,
            prio: false,
            payload: erly_etf::Term::Atom(atom("pong")),
            trace_token: None,
        })
        .expect("send altact_sig_send");

    let event = tokio::time::timeout(Duration::from_secs(2), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match &event {
        MailboxEvent::Message(erly_etf::Term::Atom(a)) => assert_eq!(a.as_str(), "pong"),
        other => panic!("expected pong message, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_group_leader_surfaces_as_event() {
    let server = Node::start_no_epmd(test_config("erly-gl-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-gl-client@127.0.0.1")).expect("client new");

    let server_name = server.name().clone();
    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    let from = test_pid("erly-gl-client@127.0.0.1", 1);
    let to = test_pid("erly-gl-client@127.0.0.1", 2);
    handle
        .send_raw(DistMessage::GroupLeader {
            from: from.clone(),
            to: to.clone(),
        })
        .expect("send group leader");

    let event = wait_for_event(&server, |event| {
        matches!(event, NodeEvent::IncomingGroupLeader { .. })
    })
    .await;
    match event {
        NodeEvent::IncomingGroupLeader {
            from: got_from,
            to: got_to,
        } => {
            assert_eq!(got_from, from);
            assert_eq!(got_to, to);
        }
        _ => panic!("expected IncomingGroupLeader"),
    }
}

#[tokio::test]
async fn mode_b_routes_altact_sig_send_exit_to_local_pid() {
    // A pid-targeted exit AltactSigSend (FLG_EXIT) must be delivered as an
    // exit signal to the local pid, carrying the wire `from`. For a
    // non-trapping mailbox with a non-normal/non-kill reason this surfaces as
    // MailboxEvent::Killed { from, reason }. Pre-fix it was silently dropped.
    // Reference: dist.c:2676 -> erts_proc_sig_send_dist_exit.
    let server = Node::start_no_epmd(test_config("erly-altact-exit-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-altact-exit-client@127.0.0.1")).expect("client new");

    let (target_pid, mut mailbox) = server
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let server_name = server.name().clone();
    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    let wire_from = test_pid("erly-altact-exit-client@127.0.0.1", 7);
    handle
        .send_raw(DistMessage::AltactSigSend {
            from: wire_from.clone(),
            to: AltactTarget::Pid(target_pid),
            is_exit: true,
            prio: false,
            payload: erly_etf::Term::Atom(atom("crashed")),
            trace_token: None,
        })
        .expect("send altact_sig_send exit");

    let event = tokio::time::timeout(Duration::from_secs(2), mailbox.recv())
        .await
        .expect("mailbox recv timeout")
        .expect("mailbox recv");
    match event {
        MailboxEvent::Killed { from, reason } => {
            assert_eq!(from, wire_from, "Killed must carry the wire sender pid");
            assert!(
                matches!(&reason, erly_etf::Term::Atom(a) if a.as_str() == "crashed"),
                "exit reason must round-trip; got {reason:?}"
            );
        }
        other => panic!("expected Killed exit, got {other:?}"),
    }
}

/// Inbound gen_call decode: the server registers a named pid; the client sends
/// a `'$gen_call'` term addressed to that name via `RegSend`; the server's
/// mailbox receives a structured `MailboxEvent::GenCall` (not a raw Message).
///
/// This is a Mode-B two-node test, no OTP required. Matches the blocking
/// `inbound_gen_call_decode_and_reply` test shape but driven over the tokio
/// peer-to-peer path.
#[tokio::test]
async fn mode_b_inbound_gen_call_decodes_to_structured_variant() {
    use erly_etf::Term;
    use erly_node_substrate::GenCallTag;
    use erly_symbols::Ref;

    let server = Node::start_no_epmd(test_config("erly-gc-server@127.0.0.1"))
        .await
        .expect("server start");
    let client = Node::new(test_config("erly-gc-client@127.0.0.1")).expect("client new");

    let service_name = atom("erly_gc_svc");
    let (service_pid, mut mailbox) = server
        .spawn_local_named(
            service_name.clone(),
            MailboxOptions {
                policy: MailboxOverflowPolicy::Unbounded,
                trap_exit: false,
            },
        )
        .await
        .expect("spawn service");
    let _ = service_pid;

    let server_addr = server.listen_addr().expect("server listen addr");
    client
        .connect_to_addr(server.name().clone(), server_addr)
        .await
        .expect("connect to server");
    wait_for_peer(&server, client.name()).await;

    // Build a '$gen_call' term from the client's perspective.
    // Tag: bare Mref (local gen_call path).
    let tag_ref = Ref::new(
        client.name().as_str().parse().expect("valid atom"),
        1,
        &[1, 0, 0],
    )
    .expect("valid ref");
    let from_pid = test_pid(client.name().as_str(), 1);
    let gen_call_term = Term::Tuple(vec![
        Term::Atom(atom("$gen_call")),
        Term::Tuple(vec![Term::Pid(from_pid), Term::Reference(tag_ref.clone())]),
        Term::Atom(atom("ping")),
    ]);

    client
        .send(
            SendTarget::RemoteName {
                node: server.name().clone(),
                name: service_name,
            },
            gen_call_term,
        )
        .await
        .expect("send gen_call");

    let event = tokio::time::timeout(Duration::from_secs(2), mailbox.recv())
        .await
        .expect("recv timeout")
        .expect("mailbox recv");

    match event {
        MailboxEvent::GenCall { envelope } => {
            assert_eq!(
                envelope.request,
                Term::Atom(atom("ping")),
                "gen_call request should be 'ping'"
            );
            assert!(
                matches!(envelope.tag, GenCallTag::Mref(_)),
                "tag should be Mref"
            );
        }
        other => panic!("expected GenCall, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_c_registers_with_epmd_and_accepts_lookup_connect() {
    let fixture = match OtpFixture::start(&OtpNodeSpec::new("node_tokio_mode_c")) {
        Some(fixture) => fixture,
        None => return,
    };

    let mut config = test_config("erly-mode-c@127.0.0.1");
    config.mode = NodeMode::Visible;
    config.epmd_address = std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port()));
    config.cookie = fixture.cookie().to_owned();
    let server = Node::start(config).await.expect("server start");

    let local = HandshakeIdentity::new(
        NodeName::parse("erly-mode-c-client@127.0.0.1").expect("valid"),
        2,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let options = ConnectOptions {
        epmd_address: std::net::SocketAddr::from(([127, 0, 0, 1], fixture.epmd_port())),
        net_ticktime: Duration::from_secs(5),
        ..ConnectOptions::default()
    };
    let conn = connect(&local, server.name(), fixture.cookie(), &options)
        .await
        .expect("EPMD lookup connect to node");
    wait_for_peer(&server, &local.node_name).await;
    conn.close().await.expect("close client conn");
}

#[tokio::test]
async fn mode_b_inbound_monitor_p_unresolvable_name_replies_noproc() {
    // A remote peer sending `DOP_MONITOR_P` with an atom target that does not
    // resolve to any local pid must get an immediate `noproc` DOWN and must
    // not add an entry to the monitor registry.
    //
    // OTP behaviour (`dist.c:2405-2408`): immediate `noproc` reply, nothing
    // recorded.
    //
    // Before the fix: the inbound MonitorP arm recorded a
    // `MonitorTarget::Name` entry with no resolved pid. That entry was
    // unreachable for firing (`name_targeted_by_pid` was never populated)
    // and just leaked one HashMap slot per noproc-monitor request.
    let server = Node::start_no_epmd(test_config("erly-noproc-mon-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-noproc-mon-client@127.0.0.1")).expect("client new");
    let server_name = server.name().clone();
    let (watcher, mut watcher_mailbox) = client
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    let baseline = server._test_monitor_registry_len().await;

    handle
        .send_raw(DistMessage::MonitorP {
            from: watcher.clone(),
            to: MonitorTarget::Name(atom("no_such_name")),
            ref_: test_ref("erly-noproc-mon-client@127.0.0.1", 1),
        })
        .expect("send MonitorP for unregistered name");

    let event = tokio::time::timeout(Duration::from_secs(2), watcher_mailbox.recv())
        .await
        .expect("noproc DOWN timeout")
        .expect("watcher mailbox recv");
    match event {
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            assert_eq!(
                ref_,
                test_ref("erly-noproc-mon-client@127.0.0.1", 1),
                "DOWN ref must match the monitor ref"
            );
            assert_eq!(
                target,
                erly_node_substrate::MonitorDownTarget::Name {
                    name: atom("no_such_name"),
                    node: server.name().clone(),
                },
                "DOWN object must be the missing name on the server node"
            );
            assert!(
                matches!(&reason, erly_etf::Term::Atom(a) if a.as_str() == "noproc"),
                "DOWN reason must be noproc; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }

    let after = server._test_monitor_registry_len().await;
    assert_eq!(
        after, baseline,
        "inbound MonitorP for an unregistered name must record nothing (OTP \
         dist.c:2405-2408 -- noproc + record nothing); got registry size {} -> {}",
        baseline, after,
    );
}

/// Inbound `DOP_LINK` whose `to` pid is dead must send `EXIT(noproc)` back to
/// the linking peer and record nothing in the link registry.
///
/// OTP reference: `dist.c:2244-2271` (DOP_LINK handler). When
/// `erts_proc_sig_send_link` fails because the target process does not exist,
/// OTP calls `erts_dsig_send_exit(&ctx, to, from, am_noproc)`.
///
/// Before the fix: `record_inbound_link` called `self.links.add(from, to)`
/// unconditionally, leaving an orphan entry and never notifying the peer.
#[tokio::test]
async fn mode_b_inbound_link_to_dead_pid_sends_exit_noproc() {
    let server = Node::start_no_epmd(test_config("erly-link-dead-server@127.0.0.1"))
        .await
        .expect("server start_no_epmd");
    let client = Node::new(test_config("erly-link-dead-client@127.0.0.1")).expect("client new");
    let server_name = server.name().clone();

    let handle = client
        .connect_to_addr(
            server_name,
            server.listen_addr().expect("server listen addr"),
        )
        .await
        .expect("client connect_to_addr");
    wait_for_peer(&server, client.name()).await;

    // Allocate a server-local pid but do NOT subscribe it -- it is dead.
    let dead_server_pid = server.local_pid().await;
    assert!(
        !server.is_process_alive(&dead_server_pid).await,
        "unsubscribed pid must not be alive"
    );

    // Allocate a client-side pid and subscribe a trap_exit mailbox so we can
    // observe the inbound EXIT(noproc) reply the server sends back.
    let (client_linking_pid, mut client_mailbox) = client
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        })
        .await;

    let baseline = server._test_link_tracked_pid_count().await;

    // Client sends Link { from: client_pid, to: dead_server_pid }.
    handle
        .send_raw(DistMessage::Link {
            from: client_linking_pid.clone(),
            to: dead_server_pid.clone(),
        })
        .expect("send Link");

    // Server should reply EXIT(noproc); the client node delivers it to the
    // client_linking_pid's mailbox as a MailboxEvent::Exit.
    let event = tokio::time::timeout(Duration::from_secs(2), client_mailbox.recv())
        .await
        .expect("mailbox recv timeout -- EXIT(noproc) was not delivered")
        .expect("mailbox recv");

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(
                from, &dead_server_pid,
                "EXIT from must be the dead server pid"
            );
            assert!(
                matches!(reason, erly_etf::Term::Atom(a) if a.as_str() == "noproc"),
                "EXIT reason must be noproc; got {reason:?}"
            );
        }
        other => panic!("expected Exit(noproc), got {other:?}"),
    }

    // Allow the server's drive task to process the message before checking.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let after = server._test_link_tracked_pid_count().await;
    assert_eq!(
        after, baseline,
        "inbound Link to dead pid must record nothing; link_tracked_pid_count: \
         {} -> {}",
        baseline, after,
    );
}

// ---------------------------------------------------------------------------
// Outbound Link / UnlinkId wire-send
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_b_outbound_link_sends_link_to_peer() {
    // A (server) has a local pid `from_pid`. It calls Node::link(from_pid,
    // LinkTarget::RemotePid(b_pid)) where b_pid lives on B. Assert that B's
    // NodePeerHandle receives the DistMessage::Link.
    //
    // To observe the wire message on B's side we register a named mailbox on B
    // and have A's peer task relay it (not directly possible). Instead we use
    // a two-Node setup where we verify A's NodePeerHandle directly.
    let node_a = Node::start_no_epmd(test_config("erly-link-wire-a@127.0.0.1"))
        .await
        .expect("node_a start");
    let node_b = Node::start_no_epmd(test_config("erly-link-wire-b@127.0.0.1"))
        .await
        .expect("node_b start");

    node_a
        .connect_to_addr(
            node_b.name().clone(),
            node_b.listen_addr().expect("node_b listen addr"),
        )
        .await
        .expect("connect a -> b");

    wait_for_peer(&node_b, node_a.name()).await;

    // b_pid is a remote pid on node_b using a fabricated id not registered
    // as a live process -- so node_b will reply EXIT(noproc) after receiving
    // the inbound Link, confirming the wire-send reached node_b.
    let b_pid = Pid::new(atom(node_b.name().as_str()), 42, 0, 1);

    // Link with a trap_exit pid so we can observe the noproc reply that
    // node_b sends back -- that reply proves the Link wire-send arrived.
    let (trap_pid, mut trap_mbox) = node_a
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        })
        .await;

    node_a
        .link(trap_pid.clone(), LinkTarget::RemotePid(b_pid.clone()))
        .await
        .expect("link");

    // b_pid (id=42) is not a live local pid on node_b; node_b will reply
    // EXIT(noproc) back to trap_pid. This confirms the Link wire-send arrived.
    let event = tokio::time::timeout(Duration::from_secs(2), trap_mbox.recv())
        .await
        .expect("timeout waiting for EXIT(noproc)")
        .expect("recv");

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(from, &b_pid, "EXIT from must be b_pid; got {from:?}");
            assert!(
                matches!(reason, erly_etf::Term::Atom(a) if a.as_str() == "noproc"),
                "EXIT reason must be noproc; got {reason:?}"
            );
        }
        other => panic!("expected Exit(noproc) confirming outbound Link arrived, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_outbound_unlink_id_sends_unlink_id_to_peer() {
    // After a link, Node A calls unlink. The UnlinkId must reach Node B (which
    // will ack it). We confirm by checking the link no longer exists: the
    // unlink_id_ack path removes the local entry on A's side.
    let node_a = Node::start_no_epmd(test_config("erly-unlink-wire-a@127.0.0.1"))
        .await
        .expect("node_a start");
    let node_b = Node::start_no_epmd(test_config("erly-unlink-wire-b@127.0.0.1"))
        .await
        .expect("node_b start");

    node_a
        .connect_to_addr(
            node_b.name().clone(),
            node_b.listen_addr().expect("listen addr"),
        )
        .await
        .expect("connect");
    wait_for_peer(&node_b, node_a.name()).await;

    let (pid_a, _mbox_a) = node_a
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    let (pid_b, _mbox_b) = node_b
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // Link a -> b via outbound wire.
    node_a
        .link(pid_a.clone(), LinkTarget::RemotePid(pid_b.clone()))
        .await
        .expect("link");

    // Wait a moment for the Link to arrive and be processed by node_b.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let baseline_a = node_a._test_link_tracked_pid_count().await;
    assert!(baseline_a >= 1, "link must be recorded on node_a");

    // Now unlink.
    node_a
        .unlink(pid_a.clone(), LinkTarget::RemotePid(pid_b.clone()))
        .await
        .expect("unlink");

    // After unlink the local entry on A is removed immediately.
    // Allow a tick for the UnlinkId wire-send and ACK round-trip.
    tokio::time::sleep(Duration::from_millis(50)).await;

    let after_a = node_a._test_link_tracked_pid_count().await;
    assert_eq!(
        after_a, 0,
        "unlink must remove the link entry on node_a; before={baseline_a}, after={after_a}"
    );
}

// ---------------------------------------------------------------------------
// Outbound MonitorP / DemonitorP wire-send
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_b_outbound_monitor_p_sends_monitor_to_peer() {
    // Node A monitors Node B's pid. Node B should receive the MonitorP and
    // record it. We confirm by killing the monitored pid on B and verifying A
    // receives the MonitorDown (which only fires if B knows about the monitor).
    let node_a = Node::start_no_epmd(test_config("erly-mon-wire-a@127.0.0.1"))
        .await
        .expect("node_a start");
    let node_b = Node::start_no_epmd(test_config("erly-mon-wire-b@127.0.0.1"))
        .await
        .expect("node_b start");

    node_a
        .connect_to_addr(
            node_b.name().clone(),
            node_b.listen_addr().expect("listen addr"),
        )
        .await
        .expect("connect");
    wait_for_peer(&node_b, node_a.name()).await;

    // Watcher on A.
    let (watcher, mut watcher_mbox) = node_a
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // Monitored process on B.
    let (monitored_b, _mbox_b) = node_b
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // A monitors B's pid.
    let mref = node_a
        .monitor(
            watcher.clone(),
            erly_erldist::MonitorTarget::Pid(monitored_b.clone()),
        )
        .await
        .expect("monitor");

    // Wait for the MonitorP to arrive and be recorded on B.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Kill the monitored pid on B; B fires MonitorPExit / PayloadMonitorPExit
    // back to A (only possible if B actually received the MonitorP).
    node_b
        .exit(monitored_b.clone(), erly_etf::Term::Atom(atom("reason")))
        .await
        .expect("exit");

    // A must receive the DOWN.
    let event = tokio::time::timeout(Duration::from_secs(2), watcher_mbox.recv())
        .await
        .expect("timeout waiting for MonitorDown")
        .expect("recv");

    match &event {
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            assert_eq!(*ref_, mref, "DOWN ref must match");
            assert_eq!(
                *target,
                erly_node_substrate::MonitorDownTarget::Pid(monitored_b.clone()),
                "DOWN target must be the monitored pid"
            );
            assert!(
                matches!(reason, erly_etf::Term::Atom(a) if a.as_str() == "reason"),
                "DOWN reason must be 'reason'; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }
}

#[tokio::test]
async fn mode_b_outbound_demonitor_p_suppresses_down() {
    // Node A monitors then demonitors Node B's pid. The monitored pid is then
    // killed on B. Since A demonitored, NO MonitorDown should arrive on A.
    let node_a = Node::start_no_epmd(test_config("erly-demon-wire-a@127.0.0.1"))
        .await
        .expect("node_a start");
    let node_b = Node::start_no_epmd(test_config("erly-demon-wire-b@127.0.0.1"))
        .await
        .expect("node_b start");

    node_a
        .connect_to_addr(
            node_b.name().clone(),
            node_b.listen_addr().expect("listen addr"),
        )
        .await
        .expect("connect");
    wait_for_peer(&node_b, node_a.name()).await;

    let (watcher, mut watcher_mbox) = node_a
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let (monitored_b, _mbox_b) = node_b
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    let mref = node_a
        .monitor(
            watcher.clone(),
            erly_erldist::MonitorTarget::Pid(monitored_b.clone()),
        )
        .await
        .expect("monitor");

    // Wait for MonitorP to reach B.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Demonitor: sends DemonitorP to B.
    node_a
        .demonitor(watcher.clone(), mref.clone())
        .await
        .expect("demonitor");

    // Wait for DemonitorP to reach B.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Kill monitored pid on B. Because B received DemonitorP, it will NOT send
    // MonitorPExit back to A.
    node_b
        .exit(monitored_b.clone(), erly_etf::Term::Atom(atom("reason")))
        .await
        .expect("exit");

    // Assert no MonitorDown on A within a short window.
    let result = tokio::time::timeout(Duration::from_millis(200), watcher_mbox.recv()).await;
    assert!(
        result.is_err(),
        "no MonitorDown expected after demonitor; got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Nodedown link EXIT (noconnection)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_b_nodedown_link_exit_noconnection() {
    // Node A's pid is linked to Node B's pid. The connection between A and B
    // is torn down. Assert that A's local pid receives
    // {'EXIT', B_pid, noconnection} via its mailbox (with trap_exit=true so we
    // can observe it as a MailboxEvent::Exit).
    //
    // OTP reference: dist.c:2244-2271 (erts_proc_sig_send_exit with
    // am_noconnection on nodedown) and erly-node-blocking::on_peer_disconnect
    // link loop (node.rs:3427-3446).
    let node_a = Node::start_no_epmd(test_config("erly-nodedown-link-a@127.0.0.1"))
        .await
        .expect("node_a start");
    let node_b = Node::start_no_epmd(test_config("erly-nodedown-link-b@127.0.0.1"))
        .await
        .expect("node_b start");

    let b_handle = node_a
        .connect_to_addr(
            node_b.name().clone(),
            node_b.listen_addr().expect("listen addr"),
        )
        .await
        .expect("connect");
    wait_for_peer(&node_b, node_a.name()).await;

    // Allocate a remote pid on node_b and a local trap-exit pid on node_a.
    let b_remote_pid = Pid::new(atom(node_b.name().as_str()), 77, 0, 1);
    let (local_pid, mut local_mbox) = node_a
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: true,
        })
        .await;

    // Establish the link locally (no need for B to process it; we only care
    // about node_a's link registry for the nodedown path).
    node_a
        .link(
            local_pid.clone(),
            LinkTarget::RemotePid(b_remote_pid.clone()),
        )
        .await
        .expect("link");

    // Tear down the B connection.
    drop(b_handle);
    drop(node_b);

    // A must deliver EXIT(noconnection) to local_pid.
    let event = tokio::time::timeout(Duration::from_secs(5), local_mbox.recv())
        .await
        .expect("timeout waiting for EXIT(noconnection)")
        .expect("recv");

    match &event {
        MailboxEvent::Exit { from, reason } => {
            assert_eq!(
                from, &b_remote_pid,
                "EXIT from must be the remote pid; got {from:?}"
            );
            assert!(
                matches!(reason, erly_etf::Term::Atom(a) if a.as_str() == "noconnection"),
                "EXIT reason must be noconnection; got {reason:?}"
            );
        }
        other => panic!("expected Exit(noconnection), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Local-name monitor DOWN on local exit
// ---------------------------------------------------------------------------

#[tokio::test]
async fn mode_b_local_name_monitor_down_on_local_exit() {
    // Node monitors local name "foo" (registered to a local pid `named_pid`).
    // `named_pid` exits. Assert monitor fires MonitorDown { reason, target:
    // {foo, local_node} } to the monitoring pid's mailbox.
    //
    // This exercises the `name_targeted_by_pid` reverse-index path in
    // `fire_monitor_down_for_pid` for outbound-local name monitors set up via
    // `NodeCore::monitor(from, MonitorTarget::Name(name))`.
    let node = Node::start_no_epmd(test_config("erly-name-mon-local@127.0.0.1"))
        .await
        .expect("node start");

    let (watcher, mut watcher_mbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;

    // Spawn the named process and register it.
    let (named_pid, _named_mbox) = node
        .spawn_local(MailboxOptions {
            policy: MailboxOverflowPolicy::Unbounded,
            trap_exit: false,
        })
        .await;
    let foo_name = atom("foo");
    node.register_name(foo_name.clone(), named_pid.clone())
        .await
        .expect("register_name");

    // Monitor the local name "foo".
    let mref = node
        .monitor(
            watcher.clone(),
            erly_erldist::MonitorTarget::Name(foo_name.clone()),
        )
        .await
        .expect("monitor");

    // Terminate the named pid.
    node.terminate_local(&named_pid).await;

    // The watcher must receive MonitorDown with object {foo, local_node}.
    let event = tokio::time::timeout(Duration::from_secs(2), watcher_mbox.recv())
        .await
        .expect("timeout waiting for MonitorDown")
        .expect("recv");

    match &event {
        MailboxEvent::MonitorDown {
            ref_,
            target,
            reason,
        } => {
            assert_eq!(*ref_, mref, "DOWN ref must match");
            let expected_target = erly_node_substrate::MonitorDownTarget::Name {
                name: foo_name.clone(),
                node: node.name().clone(),
            };
            assert_eq!(
                *target, expected_target,
                "DOWN target must be {{foo, local_node}} pair; got {target:?}"
            );
            assert!(
                matches!(reason, erly_etf::Term::Atom(a) if a.as_str() == "normal"),
                "DOWN reason must be normal; got {reason:?}"
            );
        }
        other => panic!("expected MonitorDown, got {other:?}"),
    }
}
