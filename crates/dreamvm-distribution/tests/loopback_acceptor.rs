//! Loopback acceptor integration test (v0.5 C1).
//!
//! # What this proves
//!
//! A real distribution handshake round-trip over localhost where DREAM runs the
//! *receiver* side: `DistServer` binds a listener and completes the acceptor
//! handshake against an initiator (driven via the erly `connect_at` client
//! path, which is the same initiator state machine `DistClient::connect` uses,
//! minus the EPMD port lookup). After the handshake completes, a `DOP_SEND`
//! control message sent by the initiator is routed by `DistServer::poll_all`
//! into a local process mailbox -- proving an accepted peer reuses the exact
//! retained collect/apply inbound path that outbound-initiated peers use.
//!
//! This is the analogue of `live_node.rs`: instead of DREAM dialing OTP, an
//! initiator dials DREAM. Both ends are in-process; since v0.5 C2 the acceptor's
//! `bind` registers with EPMD, so a private in-process `epmd` is started
//! in-test (no external `epmd` binary). The initiator still dials the acceptor
//! directly via `connect_at` (no EPMD lookup).
//!
//! # OTP reference
//!
//! The acceptor handshake mirrors `lib/kernel/src/dist_util.erl:202`
//! (`handshake_other_started/1`): recv_name -> send_status -> send_challenge ->
//! validate the reply digest against the cookie -> send_challenge_ack. A
//! cookie mismatch fails the digest check (`gen_digest`, `dist_util.erl:546`).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistServer;

use dreamvm_resources::{
    DistEvent as DreamDistEvent, DistInbox, OwnedMessageEnvelope, OwnedMessagePayload,
    SelectedEtfSeqTraceToken, SelectedInboundDistSpawnOptions, SelectedInboundDistSpawnRequest,
    SelectedMessageFrom, StagedToken,
};

use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};

use erly_erldist::{
    AltactTarget, PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget,
    PreparedDistSpawnReply, SpawnReplyFlags, SpawnResult,
};
use erly_erldist_tokio::{
    AsyncAdapter, ConnectOptions, DFlag, DFlags, DistEvent, DistMessage, HandshakeIdentity,
    HandshakeRole, connect_at,
};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

use common::{EpmdGuard, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "loopbackcookie";

// Since v0.5 C2, `DistServer::bind` registers with EPMD (the public erly
// `bind`), so even an otherwise-local acceptor needs a daemon to bind. The
// shared `common` harness runs a private `epmd` on an ephemeral port; the
// initiator still dials the acceptor directly via `connect_at` (no EPMD
// lookup), so the handshake + SEND routing assertions are unchanged from C1.
// EPMD registration runs against the in-process daemon (no external `epmd`).

/// A peer presenting the wrong cookie fails the acceptor-side digest check.
#[tokio::test]
async fn dream_rejects_bad_cookie_peer() {
    let daemon = EpmdGuard::start();

    let mut server = DistServer::with_epmd("dream_acc2@localhost", COOKIE, false, daemon.addr())
        .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    // Initiator dials with a DIFFERENT cookie.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer2@localhost");
        let peer = NodeName::parse("dream_acc2@localhost").unwrap();
        connect_at(addr, &id, &peer, "wrongcookie", &ConnectOptions::default()).await
    });

    // The acceptor must reject the bad-cookie peer (digest validation fails)
    // rather than recording a connection.
    let result = server
        .accept_peer_with_timeout(&mut listener, Duration::from_secs(5))
        .await;

    let _ = initiator.await;

    assert!(
        result.is_err(),
        "a bad-cookie peer must fail the acceptor handshake"
    );
}

fn selected_inbox(
    node: &str,
    creation: u32,
) -> (
    dreamvm_resources::DistInboxSender,
    dreamvm_resources::DistInboxReceiver,
) {
    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh selected loopback domain");
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(node).expect("valid node name"), creation)
            .expect("selected loopback identity is unique");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate selected loopback identity");
    DistInbox::new_in_domain(domain)
}

fn selected_trace_token(sender: ErlPid, label: u8, curr: u8, prev: u8) -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x03),
        EtfTerm::SmallInteger(label),
        EtfTerm::SmallInteger(curr),
        EtfTerm::Pid(sender),
        EtfTerm::SmallInteger(prev),
    ])
}

fn assert_selected_token(token: SelectedEtfSeqTraceToken, expected: (i64, i64)) {
    let (label, metadata) = token.into_parts();
    drop(
        label
            .prepare_plan()
            .expect("selected token label remains buildable"),
    );
    assert_eq!(metadata.selected_serial_pair(), expected);
    assert_eq!(
        (
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Send),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Receive),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Print),
        ),
        (true, true, false)
    );
    assert_eq!(
        (
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::Timestamp),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::MonotonicTimestamp),
            metadata.selected_flag(dreamvm_resources::SeqTraceFlag::StrictMonotonicTimestamp),
        ),
        (false, false, false)
    );
    assert!(
        metadata.sender.is_some(),
        "wire token retains its sender pid"
    );
}

fn assert_selected_message(
    message: OwnedMessageEnvelope,
    expected_token: Option<(i64, i64)>,
    peer_node: &str,
) {
    let (payload, token, priority, from) = message.into_parts();
    assert!(!priority, "ordinary loopback sends are not priority sends");
    assert_eq!(
        from,
        SelectedMessageFrom::Atom(
            erly_symbols::Atom::from_utf8(peer_node.as_bytes()).expect("peer atom")
        )
    );
    let OwnedMessagePayload::Etf(payload) = payload else {
        panic!("selected wire payload must remain a compiled ETF recipe")
    };
    drop(
        payload
            .prepare_plan()
            .expect("selected wire payload remains buildable"),
    );
    match (token, expected_token) {
        (StagedToken::Reset, None) => {}
        (StagedToken::InstallEtf(token), Some(expected)) => {
            assert_selected_token(token, expected);
        }
        (other, expected) => {
            panic!("unexpected selected token state {other:?} for {expected:?}")
        }
    }
}

fn preencoded(term: &EtfTerm) -> PreencodedEtfTerm {
    let mut body = Vec::new();
    erly_etf::encode_term(term, &mut body);
    PreencodedEtfTerm::try_from_chunks(vec![body.into_boxed_slice()])
        .expect("one canonical ETF term body")
}

fn flush_selected_frame(peer: &mut dreamvm_distribution::PeerConnection) {
    for _ in 0..16 {
        if !peer.has_pending_selected_prepared_write() {
            return;
        }
        peer.backstop_flush()
            .expect("selected loopback backstop flushes one frame segment");
    }
    assert!(
        !peer.has_pending_selected_prepared_write(),
        "selected loopback prepared frame must drain"
    );
}

/// The selected acceptor keeps inbound wire payloads as recipes until the
/// scheduler owns their destination. A spawn reply traverses the same real
/// socket through the prepared reply head.

#[tokio::test]
async fn selected_acceptor_routes_typed_fifo_and_replies_to_spawn() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let local_node = "dream_selected_in@localhost";
    let remote_node = "peer_selected_in@localhost";
    let mut server = DistServer::with_epmd(local_node, COOKIE, false, daemon.addr())
        .expect("valid selected acceptor node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind selected acceptor");
    let creation = listener.creation();
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();
    let (inbox, receiver) = selected_inbox(local_node, creation);
    let target = inbox
        .identity_domain()
        .mint_pid(7, 0)
        .expect("mint local selected destination");
    let child = inbox
        .identity_domain()
        .mint_pid(8, 0)
        .expect("mint selected spawn child");
    atom_table
        .intern("selected_loopback_name")
        .expect("selected registered name fits the atom table");

    let initiator = tokio::spawn(async move {
        let id = initiator_identity(remote_node);
        let peer = NodeName::parse(local_node).unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("selected initiator handshake")
    });
    let (_peer_node, mut dream_peer) = server
        .accept_peer(&mut listener)
        .await
        .expect("selected acceptor handshake");
    dream_peer
        .bind_inbound_domain(inbox.identity_domain())
        .expect("bind the accepted connection to its exact receiving VM");
    let mut peer = initiator.await.expect("initiator task must not panic");

    let remote_atom = erly_symbols::Atom::from_utf8(remote_node.as_bytes()).expect("remote atom");
    let remote_sender = ErlPid::new(remote_atom.clone(), 1, 0, 1);
    let token = selected_trace_token(remote_sender.clone(), 42, 7, 6);
    let request_ref = ErlRef::new(remote_atom, 1, &[1, 0, 0]).expect("valid request ref");

    peer.send(DistMessage::Send {
        to: target.to_erly(),
        message: EtfTerm::Integer(4242),
        trace_token: None,
    })
    .await
    .expect("plain SEND flushes");
    peer.send(DistMessage::SendSender {
        from: remote_sender.clone(),
        to: target.to_erly(),
        message: EtfTerm::SmallInteger(99),
        trace_token: Some(token.clone()),
    })
    .await
    .expect("SEND_SENDER_TT flushes");
    peer.send(DistMessage::RegSend {
        from: remote_sender.clone(),
        to_name: erly_symbols::Atom::from_utf8(b"selected_loopback_name").expect("name atom"),
        message: EtfTerm::SmallInteger(77),
        trace_token: Some(token.clone()),
    })
    .await
    .expect("REG_SEND_TT flushes");
    peer.send(DistMessage::Exit {
        from: remote_sender.clone(),
        to: target.to_erly(),
        reason: EtfTerm::Tuple(vec![
            EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"shutdown").expect("reason atom")),
            EtfTerm::SmallInteger(9),
        ]),
        trace_token: Some(token),
    })
    .await
    .expect("EXIT_TT flushes");
    peer.send(DistMessage::SpawnRequest {
        request_id: request_ref.clone(),
        from: remote_sender.clone(),
        group_leader: remote_sender.clone(),
        module: erly_symbols::Atom::from_utf8(b"erlang").expect("module atom"),
        function: erly_symbols::Atom::from_utf8(b"node").expect("function atom"),
        arity: 0,
        arg_list: EtfTerm::Nil,
        options: Vec::new().into(),
        trace_token: None,
    })
    .await
    .expect("SPAWN_REQUEST flushes");

    let mut routed = 0;
    for _ in 0..50 {
        let events = dream_peer
            .poll_events(Duration::from_millis(20))
            .await
            .expect("poll selected inbound socket");
        let outcome = dream_peer
            .route_events_to_inbox(events, &inbox, &atom_table)
            .await
            .expect("route selected inbound events");
        assert!(outcome.closed.is_none(), "selected peer remains connected");
        routed += outcome.routed;
        if routed == 5 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(routed, 5, "every selected frame reaches the typed FIFO");

    let DreamDistEvent::Send { to, message } = receiver.take_front().expect("plain SEND head")
    else {
        panic!("first selected head must be SEND")
    };
    assert_eq!(to.to_erly(), target.to_erly());
    assert_selected_message(message, None, remote_node);

    let DreamDistEvent::Send { to, message } = receiver.take_front().expect("traced SEND head")
    else {
        panic!("second selected head must be SEND_SENDER_TT")
    };
    assert_eq!(to.to_erly(), target.to_erly());
    assert_selected_message(message, Some((6, 7)), remote_node);

    let DreamDistEvent::RegSend { to_name, message } =
        receiver.take_front().expect("registered SEND head")
    else {
        panic!("third selected head must be REG_SEND_TT")
    };
    assert_eq!(to_name, "selected_loopback_name");
    assert_selected_message(message, Some((6, 7)), remote_node);

    let DreamDistEvent::Exit {
        to,
        envelope,
        link_exit,
        ..
    } = receiver.take_front().expect("EXIT_TT head")
    else {
        panic!("fourth selected head must be EXIT_TT")
    };
    assert_eq!(to.to_erly(), target.to_erly());
    assert!(link_exit);
    assert!(envelope.has_trace_token());
    let (reason, trace_token) = envelope.into_parts();
    drop(
        reason
            .into_recipe()
            .expect("non-sentinel exit reason remains a recipe")
            .prepare_plan()
            .expect("selected exit reason remains buildable"),
    );
    assert_selected_token(trace_token.expect("EXIT_TT carries a token"), (6, 7));

    let DreamDistEvent::SpawnRequest {
        peer_node,
        request_id,
        from,
        request,
        ..
    } = receiver.take_front().expect("SPAWN_REQUEST head")
    else {
        panic!("fifth selected head must be SPAWN_REQUEST")
    };
    assert_eq!(peer_node, NodeName::parse(remote_node).unwrap());
    assert_eq!(request_id.to_erly(), request_ref);
    assert_eq!(from.to_erly(), remote_sender);
    let SelectedInboundDistSpawnRequest::Build {
        module,
        function,
        arity,
        arguments,
        options,
    } = request
    else {
        panic!("valid selected spawn request must retain a build recipe")
    };
    assert_eq!(module.as_str(), "erlang");
    assert_eq!(function.as_str(), "node");
    assert_eq!(arity, 0);
    assert_eq!(options, SelectedInboundDistSpawnOptions::default());
    drop(
        arguments
            .prepare_plan()
            .expect("spawn arguments remain buildable"),
    );
    assert!(
        receiver.take_front().is_none(),
        "selected FIFO is exhausted"
    );

    let reply = PreparedDistSpawnReply::new(
        request_ref.clone(),
        remote_sender.clone(),
        SpawnReplyFlags::from_raw(0),
        SpawnResult::Spawned(child.to_erly()),
    );
    let frame = dream_peer
        .prepare_selected_preencoded_spawn_reply(reply)
        .expect("prepare selected SPAWN_REPLY");
    dream_peer
        .commit_selected_prepared_spawn_reply(
            frame,
            Some(&child),
            &remote_sender,
            &request_ref,
            false,
            false,
            || Ok::<_, core::convert::Infallible>(()),
        )
        .expect("commit selected SPAWN_REPLY");
    flush_selected_frame(&mut dream_peer);

    let mut spawned = None;
    for _ in 0..50 {
        let events = peer
            .poll_with_timeout(Duration::from_millis(20))
            .await
            .expect("poll selected SPAWN_REPLY");
        for event in events {
            if let DistEvent::Message(message) = event
                && let DistMessage::SpawnReply {
                    request_id: observed,
                    result,
                    ..
                } = *message
                && observed == request_ref
            {
                spawned = Some(result);
            }
        }
        if spawned.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        spawned,
        Some(SpawnResult::Spawned(child.to_erly())),
        "prepared SPAWN_REPLY crosses the real loopback socket"
    );
    let _ = peer.close().await;
}

fn assert_wire_token(token: EtfTerm, expected_sender: &ErlPid) {
    let EtfTerm::Tuple(ref fields) = token else {
        panic!("wire sequence token must be a tuple")
    };
    assert_eq!(fields.len(), 5, "wire sequence token has five fields");
    let integer = |term: &EtfTerm| match term {
        EtfTerm::SmallInteger(value) => i64::from(*value),
        EtfTerm::Integer(value) => i64::from(*value),
        other => panic!("wire sequence token field must be an integer: {other:?}"),
    };
    assert_eq!(integer(&fields[0]), 0x03);
    assert_eq!(integer(&fields[1]), 77);
    assert_eq!(integer(&fields[2]), 5);
    assert_eq!(&fields[3], &EtfTerm::Pid(expected_sender.clone()));
    assert_eq!(integer(&fields[4]), 4);
}

/// Selected outbound pid and alias sends use prepared frames on the same real
/// acceptor socket. Both wire forms retain the complete sequence token.

#[tokio::test]
async fn selected_acceptor_emits_prepared_pid_and_alias_trace_sends() {
    let daemon = EpmdGuard::start();
    let local_node = "dream_selected_out@localhost";
    let remote_node = "peer_selected_out@localhost";
    let mut server = DistServer::with_epmd(local_node, COOKIE, false, daemon.addr())
        .expect("valid selected outbound node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind selected outbound acceptor");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let base = initiator_identity(remote_node);
        let identity = HandshakeIdentity::new(
            NodeName::parse(remote_node).unwrap(),
            base.creation(),
            HandshakeRole::Initiator,
            DFlags::from_bits(base.dflags.bits() | DFlag::Alias.bits() | DFlag::AltactSig.bits()),
        );
        let peer = NodeName::parse(local_node).unwrap();
        connect_at(addr, &identity, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("selected outbound initiator handshake")
    });
    let (_peer_node, mut dream_peer) = server
        .accept_peer(&mut listener)
        .await
        .expect("selected outbound acceptor handshake");
    let mut peer = initiator.await.expect("initiator task must not panic");

    let local_atom = erly_symbols::Atom::from_utf8(local_node.as_bytes()).expect("local atom");
    let remote_atom = erly_symbols::Atom::from_utf8(remote_node.as_bytes()).expect("remote atom");
    let from = ErlPid::new(local_atom, 3, 0, listener.creation());
    let target = ErlPid::new(remote_atom.clone(), 7, 0, 1);
    let alias = ErlRef::new(remote_atom, 1, &[42, 7, 3]).expect("valid remote alias");
    let token = selected_trace_token(from.clone(), 77, 5, 4);

    let pid_frame = dream_peer
        .prepare_selected_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Pid {
                pid: target.clone(),
                priority: false,
            },
            Some(preencoded(&token)),
            preencoded(&EtfTerm::Integer(1234)),
        ))
        .expect("prepare selected pid send");
    dream_peer
        .commit_selected_prepared_send(pid_frame, None, || Ok::<_, core::convert::Infallible>(()))
        .expect("commit selected pid send");
    flush_selected_frame(&mut dream_peer);

    let mut observed_pid = false;
    for _ in 0..50 {
        let events = peer
            .poll_with_timeout(Duration::from_millis(20))
            .await
            .expect("poll selected pid send");
        for event in events {
            let DistEvent::Message(message) = event else {
                continue;
            };
            match *message {
                DistMessage::SendSender {
                    from: observed_from,
                    to,
                    message,
                    trace_token: Some(trace_token),
                } => {
                    assert_eq!(observed_from, from);
                    assert_eq!(to, target);
                    assert_eq!(message, EtfTerm::Integer(1234));
                    assert_wire_token(trace_token, &from);
                    observed_pid = true;
                }
                DistMessage::Send {
                    to,
                    message,
                    trace_token: Some(trace_token),
                } => {
                    assert_eq!(to, target);
                    assert_eq!(message, EtfTerm::Integer(1234));
                    assert_wire_token(trace_token, &from);
                    observed_pid = true;
                }
                _ => {}
            }
        }
        if observed_pid {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(observed_pid, "prepared pid send crosses the real socket");

    let alias_frame = dream_peer
        .prepare_selected_preencoded_send(PreparedDistSend::new(
            from.clone(),
            PreparedDistSendTarget::Alias {
                alias: alias.clone(),
                priority: false,
            },
            Some(preencoded(&token)),
            preencoded(&EtfTerm::Integer(5678)),
        ))
        .expect("prepare selected alias send");
    dream_peer
        .commit_selected_prepared_send(alias_frame, None, || Ok::<_, core::convert::Infallible>(()))
        .expect("commit selected alias send");
    flush_selected_frame(&mut dream_peer);

    let mut observed_alias = false;
    for _ in 0..50 {
        let events = peer
            .poll_with_timeout(Duration::from_millis(20))
            .await
            .expect("poll selected alias send");
        for event in events {
            let DistEvent::Message(message) = event else {
                continue;
            };
            match *message {
                DistMessage::AltactSigSend {
                    to: AltactTarget::Alias(observed),
                    is_exit: false,
                    prio: false,
                    payload,
                    trace_token: Some(trace_token),
                    ..
                } => {
                    assert_eq!(observed, alias);
                    assert_eq!(payload, EtfTerm::Integer(5678));
                    assert_wire_token(trace_token, &from);
                    observed_alias = true;
                }
                DistMessage::AliasSend {
                    alias: observed,
                    message,
                    trace_token: Some(trace_token),
                    ..
                } => {
                    assert_eq!(observed, alias);
                    assert_eq!(message, EtfTerm::Integer(5678));
                    assert_wire_token(trace_token, &from);
                    observed_alias = true;
                }
                _ => {}
            }
        }
        if observed_alias {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        observed_alias,
        "prepared alias send crosses the real socket"
    );
    let _ = peer.close().await;
}
