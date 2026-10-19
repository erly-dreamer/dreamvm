use super::*;
use crate::client::{DistClient, default_dflags};
use crate::dist_link_table::DistLocalMonitorEntry;
use erly_erldist_tokio::{ConnectOptions, HandshakeIdentity, HandshakeRole, connect_at};

/// A linked or monitoring process cannot tell one connection-loss cause
/// from another: OTP's teardown hardcodes `noconnection` for both signal
/// kinds (`dist.c` `monitor_connection_down` /
/// `erts_proc_sig_send_link_exit_noconnection`). The cause reaches only
/// `monitor_nodes` subscribers, through the `nodedown_reason` info-field.
#[test]
fn every_node_down_cause_exits_links_and_monitors_with_noconnection() {
    for cause in [
        NodeDownCause::ConnectionClosed,
        NodeDownCause::NetTickTimeout,
        NodeDownCause::SendNetTickFailed,
        NodeDownCause::BadFrame,
    ] {
        assert_eq!(
            cause.exit_reason_atom(),
            "noconnection",
            "{cause:?} must not leak its cause into a link/monitor exit reason"
        );
    }
}

fn dynamic_identity_owner() -> (VmIdentityDomain, VmIdentityIncarnationToken) {
    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh domain reserves a dynamic incarnation");
    (domain, owner)
}

fn distributed_identity(node: &str, creation: u32) -> VmIdentityDomain {
    let domain = VmIdentityDomain::new();
    let owner = domain.begin_distribution_incarnation().unwrap();
    let mut reservation =
        NodeIdentityReservation::exact(NodeName::parse(node).unwrap(), creation).unwrap();
    domain
        .activate_distribution(&owner, &mut reservation)
        .unwrap();
    domain
}

#[test]
fn net_ticktime_builder_changes_future_connection_configuration() {
    let client = DistClient::new("client@localhost", "cookie").expect("valid client identity");
    assert_eq!(client.net_ticktime, std::time::Duration::from_secs(60));

    let client = client.with_net_ticktime(std::time::Duration::from_secs(7));
    let client = client.with_tick_intensity(100);
    assert_eq!(client.net_ticktime, std::time::Duration::from_secs(7));
    assert_eq!(client.tick_intensity, 100);
}

/// A peer that connects and then stops reading must not be able to stop
/// this node or consume a refused selected FIFO head.
///
/// The DATA path already contains such a peer: `dispatch_with_backpressure`
/// enqueues the frame, does one NON-BLOCKING `try_flush`, and leaves the
/// residual queued behind the `+zdbbl` watermark, suspending the sending
/// BEAM process rather than the node. Every CONTROL signal
/// (`DOP_LINK`, `DOP_UNLINK_ID`, `DOP_EXIT2`, `DOP_MONITOR_P`,
/// `DOP_SPAWN_REQUEST`, ...) instead awaited `conn.send`, which is
/// `write_all` on the socket -- erly's own doc for it says "a slow peer
/// stalls the sending task". The node coordinator awaits those flushes
/// serially on the task that also drives the scheduler
/// (`drive_scheduler_once_with_read_window`), so one stalled peer stopped
/// every BEAM process on the node, not just the linker.
///
/// OTP does not have this asymmetry: `erts_dsig_send_link` ->
/// `dsig_send_ctl` -> `erts_dsig_send` reaches
/// `ERTS_DSIG_SEND_PHASE_SEND`, which enqueues onto `dep->out_queue` under
/// the same `qsize` / `ERTS_DE_QFLG_BUSY` accounting the data path uses and
/// never writes the socket synchronously
/// (`erts/emulator/beam/dist.c`, OTP 29.0.5).
#[tokio::test]
async fn a_stalled_peer_preserves_the_nonblocking_output_contract() {
    let (mut peer, stalled_server) = connected_test_peer().await;
    // The peer stays connected and never reads. Holding the connection
    // without polling it is what a real stalled peer looks like: the socket
    // is alive, so writes are accepted until the receive window and the
    // local send buffer are both full, and then they block forever.
    let _stalled_server = stalled_server;

    let remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 22, 0, 0);
    let local = ErlPid::new("client@127.0.0.1".parse().unwrap(), 11, 0, 0);
    // Fill the socket through the DATA path, which is already non-blocking,
    // until bytes genuinely accumulate. Without this the control send below
    // would find a writable socket and pass whether or not it blocks.
    let mut queued = 0;
    for _ in 0..64 {
        {
            use erly_erldist::PreencodedEtfTerm;

            // The prepared transport enforces its bounded pending-write
            // budget before installation. Leave enough of that budget for
            // the following FIFO head while still accumulating until
            // the peer socket is observably backed up.
            let payload_len = 64_u32 * 1024;
            let mut payload = Vec::with_capacity(payload_len as usize + 5);
            payload.push(109);
            payload.extend_from_slice(&payload_len.to_be_bytes());
            payload.resize(payload_len as usize + 5, 0x5a);
            let payload = PreencodedEtfTerm::try_from_chunks(vec![payload.into_boxed_slice()])
                .expect("one valid BINARY_EXT body");
            let frame = peer
                .prepare_selected_preencoded_send(PreparedDistSend::new(
                    local.clone(),
                    PreparedDistSendTarget::Pid {
                        pid: remote.clone(),
                        priority: false,
                    },
                    None,
                    payload,
                ))
                .expect("the selected payload frames within the peer budget");
            peer.commit_selected_prepared_send(frame, None, || {
                Ok::<_, core::convert::Infallible>(())
            })
            .expect("the accumulating selected path must not fail on a stalled peer");
        }
        queued = peer.pending_write_bytes();
        if queued > 0 {
            break;
        }
    }
    assert!(
        queued > 0,
        "the probe must genuinely back the peer's socket up before it can \
         prove anything about a later output attempt"
    );

    {
        use erly_erldist::{PreencodedEtfTerm, PreparedFrameAdmissionFailureKind};

        let payload = PreencodedEtfTerm::try_from_chunks(vec![vec![97, 7].into_boxed_slice()])
            .expect("one valid SMALL_INTEGER_EXT body");
        let frame = peer
            .prepare_selected_preencoded_send(PreparedDistSend::new(
                local,
                PreparedDistSendTarget::Pid {
                    pid: remote,
                    priority: false,
                },
                None,
                payload,
            ))
            .expect("the selected retry head frames within the peer budget");
        let frame_len = frame.remaining_len();
        let mut published = false;
        let failure = peer
            .commit_selected_prepared_send(frame, None, || {
                published = true;
                Ok::<_, core::convert::Infallible>(())
            })
            .expect_err("older bytes must retain the selected FIFO head");
        let SelectedPreparedSendCommitFailure::Precommit(PreparedFrameCommitFailure::Admission(
            failure,
        )) = failure
        else {
            panic!("the stalled peer must reject before publication")
        };
        let (kind, frame) = failure.into_parts();
        assert_eq!(
            kind,
            PreparedFrameAdmissionFailureKind::QueueBusy {
                pending_bytes: queued,
            }
        );
        assert_eq!(frame.remaining_len(), frame_len, "exact head returned");
        assert!(!published, "queue refusal cannot publish caller state");
        assert_eq!(
            peer.pending_write_bytes(),
            queued,
            "queue refusal cannot mutate older output"
        );
    }
}

async fn connected_test_peer() -> (PeerConnection, erly_erldist_tokio::DistConnection) {
    use std::net::SocketAddr;
    use std::time::Duration;

    use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

    const COOKIE: &str = "monitor-recipient-test";
    let server_name = NodeName::parse("server@127.0.0.1").expect("valid server name");
    let client_name = NodeName::parse("client@127.0.0.1").expect("valid client name");
    let server_id = HandshakeIdentity::new(
        server_name.clone(),
        2,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &server_id,
        COOKIE,
        "127.0.0.1:0".parse::<SocketAddr>().unwrap(),
        AcceptOptions::default(),
    )
    .await
    .expect("bind test distribution listener");
    let address = listener.local_addr();

    let client_id =
        HandshakeIdentity::new(client_name, 1, HandshakeRole::Initiator, DFlags::default());
    let connect = tokio::spawn(async move {
        connect_at(
            address,
            &client_id,
            &server_name,
            COOKIE,
            &ConnectOptions {
                connect_timeout: Duration::from_secs(5),
                handshake_timeout: Duration::from_secs(5),
                ..ConnectOptions::default()
            },
        )
        .await
        .expect("connect test distribution peer")
    });
    let server_connection = listener
        .accept()
        .await
        .expect("accept test distribution peer");
    let client_connection = connect.await.expect("client connect task");
    let peer = PeerConnection::assemble(
        DistTransport::plain(
            client_connection,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        ),
        2,
        DFlags::default(),
        crate::DEFAULT_DIST_BUF_BUSY_LIMIT,
    );
    (peer, server_connection)
}

async fn next_test_message(connection: &mut erly_erldist_tokio::DistConnection) -> DistMessage {
    use std::time::Duration;

    for _ in 0..8 {
        for event in connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll selected owned exit")
        {
            if let DistEvent::Message(message) = event {
                return *message;
            }
        }
    }
    panic!("selected owned exit did not reach the peer");
}

#[tokio::test]
async fn selected_owned_exit2_preserves_payload_alias_and_priority_forms() {
    let (mut peer, mut remote) = connected_test_peer().await;
    let local_node = Atom::known("client@127.0.0.1");
    let remote_node = Atom::known("server@127.0.0.1");
    let from = DreamPid::external(ErlPid::new(local_node, 71, 0, 1));
    let target = DreamPid::external(ErlPid::new(remote_node.clone(), 72, 0, 2));
    let alias = DreamRef::external(ErlRef::new(remote_node, 2, &[73, 79]).unwrap());

    peer.send_exit2_owned(
        &from,
        &target,
        OwnedTerm::portable_atom(Atom::known("payload_reason")),
    )
    .await
    .unwrap();
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::PayloadExit2 {
            from: wire_from,
            to: wire_to,
            reason: EtfTerm::Atom(ref atom),
            trace_token: None,
        } if wire_from == from.to_erly()
            && wire_to == target.to_erly()
            && atom.as_str() == "payload_reason"
    ));

    peer.send_exit2_preencoded_priority(
        &from,
        &target,
        EtfTerm::Atom(Atom::known("pid_priority_reason")),
        None,
        true,
    )
    .await
    .unwrap();
    assert!(matches!(next_test_message(&mut remote).await,
        DistMessage::AltactSigSend {
            from: wire_from, to: AltactTarget::Pid(wire_to), is_exit: true,
            prio: true, payload: EtfTerm::Atom(ref atom), trace_token: None,
        } if wire_from == from.to_erly() && wire_to == target.to_erly()
            && atom.as_str() == "pid_priority_reason"));

    assert!(
        peer.send_exit2_alias_owned(
            &from,
            &alias,
            OwnedTerm::portable_atom(Atom::known("priority_reason")),
            true,
        )
        .await
        .unwrap()
    );
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::AltactSigSend {
            from: wire_from,
            to: AltactTarget::Alias(wire_alias),
            is_exit: true,
            prio: true,
            payload: EtfTerm::Atom(ref atom),
            trace_token: None,
        } if wire_from == from.to_erly()
            && wire_alias == alias.to_erly()
            && atom.as_str() == "priority_reason"
    ));

    peer.negotiated_flags = peer
        .negotiated_flags
        .clear(DFlag::ExitPayload)
        .clear(DFlag::AltactSig);
    peer.send_exit2_preencoded_priority(
        &from,
        &target,
        EtfTerm::Atom(Atom::known("legacy_reason")),
        None,
        true,
    )
    .await
    .unwrap();
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::Exit2 {
            from: wire_from,
            to: wire_to,
            reason: EtfTerm::Atom(ref atom),
            trace_token: None,
        } if wire_from == from.to_erly()
            && wire_to == target.to_erly()
            && atom.as_str() == "legacy_reason"
    ));

    assert!(
        !peer
            .send_exit2_alias_owned(
                &from,
                &alias,
                OwnedTerm::portable_atom(Atom::known("dropped_reason")),
                true,
            )
            .await
            .unwrap()
    );
    let events = remote
        .poll_with_timeout(std::time::Duration::from_millis(250))
        .await
        .unwrap();
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, DistEvent::Message(_))),
        "a peer without AltactSig has no alias-exit wire form"
    );
}

#[tokio::test]
async fn dialed_peer_releases_its_exact_pair_on_drop() {
    use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

    let peer_node = NodeName::parse("lease-server@127.0.0.1").unwrap();
    let local_node = NodeName::parse("lease-client@127.0.0.1").unwrap();
    let peer_identity = HandshakeIdentity::new(
        peer_node.clone(),
        52,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &peer_identity,
        "peer-lease-test",
        "127.0.0.1:0".parse().unwrap(),
        AcceptOptions::default(),
    )
    .await
    .unwrap();
    let address = listener.local_addr();
    let dial = tokio::spawn({
        let peer_node = peer_node.clone();
        async move {
            let local_identity =
                HandshakeIdentity::new(local_node, 51, HandshakeRole::Initiator, DFlags::default());
            connect_at(
                address,
                &local_identity,
                &peer_node,
                "peer-lease-test",
                &ConnectOptions::default(),
            )
            .await
            .unwrap()
        }
    });
    let server_connection = listener.accept().await.unwrap();
    let client_connection = dial.await.unwrap();
    let peer = PeerConnection::assemble(
        DistTransport::plain(
            client_connection,
            Arc::new(dreamvm_resources::io_accounting::IoAccounting::new()),
        ),
        52,
        DFlags::default(),
        crate::DEFAULT_DIST_BUF_BUSY_LIMIT,
    );

    assert!(NodeIdentityReservation::exact(peer_node.clone(), 52).is_err());
    drop(peer);
    assert!(NodeIdentityReservation::exact(peer_node, 52).is_ok());
    drop(server_connection);
}

#[tokio::test]
async fn standalone_dynamic_client_rejects_before_opening_a_transport() {
    let client = DistClient::dynamic("127.0.0.1", "standalone-dynamic").unwrap();
    let peer = NodeName::parse("unreachable@127.0.0.1").unwrap();
    let unused_address = "127.0.0.1:1".parse().unwrap();

    assert!(matches!(
        client.connect_peer_at(&peer, unused_address).await,
        Err(DistError::DynamicNameAdoptionOwnerRequired)
    ));
}

#[tokio::test]
async fn dynamic_peer_retains_its_pending_local_reservation_until_adoption_or_drop() {
    use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

    const COOKIE: &str = "dynamic-pending-reservation";
    let assigned = NodeName::parse("pending-assigned@127.0.0.1").unwrap();
    let peer_node = NodeName::parse("pending-assigner@127.0.0.1").unwrap();
    let peer_identity = HandshakeIdentity::new(
        peer_node.clone(),
        61,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &peer_identity,
        COOKIE,
        "127.0.0.1:0".parse().unwrap(),
        AcceptOptions {
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), 62))
            })),
            ..AcceptOptions::default()
        },
    )
    .await
    .unwrap();
    let address = listener.local_addr();
    let atom_table = Arc::new(AtomTable::default());
    let client = DistClient::dynamic("127.0.0.1", COOKIE).unwrap();
    let (domain, owner) = dynamic_identity_owner();

    let (accepted, connected) = tokio::join!(
        listener.accept(),
        client.connect_peer_at_for_adoption(&peer_node, address, &owner),
    );
    let server_connection = accepted.unwrap();
    let mut peer = connected.unwrap();

    let pending = peer
        .pending_local_identity()
        .expect("dynamic peer retains the assigned identity until adoption");
    assert_eq!(pending.node(), &assigned);
    assert_eq!(pending.creation(), 62);
    assert!(NodeIdentityReservation::exact(assigned.clone(), 62).is_err());
    assert!(matches!(
        peer.backstop_flush(),
        Err(DistError::DynamicNameAdoptionPending)
    ));

    {
        let (inbox, _receiver) = DistInbox::new_in_domain(VmIdentityDomain::new());
        assert!(matches!(
            peer.route_events_to_inbox(Vec::new(), &inbox, &atom_table)
                .await,
            Err(RouteEventsFailure {
                error: DistError::DynamicNameAdoptionPending,
                ..
            })
        ));
    }

    // A raw handshaked peer is not yet a Node-admitted controller. Supply
    // the same canonical allocator seat before committing its NameMe owner.
    let controller_ids = dreamvm_port::PortIdGenerator::new();
    let controller_id = controller_ids.try_next().expect("one controller ID");
    peer.retain_controller_id(controller_id);
    peer.set_dist_buf_busy_limit(17);
    assert_eq!(
        peer.activate_pending_local_identity(&domain, &owner)
            .expect("the retained NameMe reservation commits"),
        Some(VmWireIdentity::new(assigned.clone(), 62))
    );
    assert!(peer.pending_local_identity().is_none());
    assert_eq!(
        peer.out_queue.shared().limit(),
        17,
        "activation preserves a limit changed while the peer was quarantined"
    );

    let sender = domain.mint_pid(1, 0).expect("active local sender");
    peer.out_queue.note_frame_queued(Some(&sender), 17);
    let suspends = peer.take_busy_dist_suspends();
    assert_eq!(suspends.len(), 1);
    assert_eq!(
        suspends[0].1.local_parts(&domain),
        Some(controller_id),
        "the post-commit dist port retains exact VM provenance"
    );

    drop(peer);
    domain
        .finish_distribution_stop(owner)
        .expect("test owner releases the adopted identity");
    assert!(NodeIdentityReservation::exact(assigned, 62).is_ok());
    drop(server_connection);
}

#[tokio::test]
async fn dynamic_collision_rejects_before_challenge_reply_and_preserves_the_live_pair() {
    use erly_erldist_tokio::{AcceptOptions, DistTokioError, bind_without_epmd};

    const COOKIE: &str = "dynamic-collision-rejection";
    let assigned = NodeName::parse("collision-assigned@127.0.0.1").unwrap();
    let peer_node = NodeName::parse("collision-assigner@127.0.0.1").unwrap();
    let blocker = ExternalNodeLease::acquire(assigned.clone(), 72);
    let peer_identity = HandshakeIdentity::new(
        peer_node.clone(),
        71,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &peer_identity,
        COOKIE,
        "127.0.0.1:0".parse().unwrap(),
        AcceptOptions {
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), 72))
            })),
            ..AcceptOptions::default()
        },
    )
    .await
    .unwrap();
    let address = listener.local_addr();
    let client = DistClient::dynamic("127.0.0.1", COOKIE).unwrap();
    let (_domain, owner) = dynamic_identity_owner();

    let (accepted, connected) = tokio::join!(
        listener.accept_with_timeout(std::time::Duration::from_secs(5)),
        client.connect_peer_at_for_adoption(&peer_node, address, &owner),
    );
    let source = match connected {
        Ok(_) => panic!("the live pair must reject admission"),
        Err(DistError::Connection(DistTokioError::DynamicNameRejected {
            name,
            creation,
            source,
        })) => {
            assert_eq!(name, assigned);
            assert_eq!(creation, 72);
            source
        }
        Err(other) => panic!("expected a dynamic-name collision, got {other:?}"),
    };
    assert!(
        source
            .downcast_ref::<dreamvm_term::NodeIdentityCollision>()
            .is_some()
    );
    assert!(
        matches!(
            accepted,
            Err(DistTokioError::ClosedDuringHandshake {
                reason: erly_erldist::CloseReason::Eof,
            })
        ),
        "the acceptor must see EOF before a challenge reply; got {accepted:?}"
    );
    assert!(NodeIdentityReservation::exact(assigned.clone(), 72).is_err());

    drop(blocker);
    assert!(NodeIdentityReservation::exact(assigned, 72).is_ok());
}

#[tokio::test]
async fn dynamic_auth_failure_rolls_back_the_admitted_local_pair() {
    use erly_erldist_tokio::{AcceptOptions, bind_without_epmd};

    let assigned = NodeName::parse("auth-rollback-assigned@127.0.0.1").unwrap();
    let peer_node = NodeName::parse("auth-rollback-assigner@127.0.0.1").unwrap();
    let peer_identity = HandshakeIdentity::new(
        peer_node.clone(),
        81,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    let mut listener = bind_without_epmd(
        &peer_identity,
        "server-cookie",
        "127.0.0.1:0".parse().unwrap(),
        AcceptOptions {
            dynamic_name_assigner: Some(Arc::new({
                let assigned = assigned.clone();
                move |_| Some((assigned.clone(), 82))
            })),
            ..AcceptOptions::default()
        },
    )
    .await
    .unwrap();
    let address = listener.local_addr();
    let client = DistClient::dynamic("127.0.0.1", "wrong-client-cookie").unwrap();
    let (_domain, owner) = dynamic_identity_owner();

    let (accepted, connected) = tokio::join!(
        listener.accept_with_timeout(std::time::Duration::from_secs(5)),
        client.connect_peer_at_for_adoption(&peer_node, address, &owner),
    );
    assert!(accepted.is_err());
    assert!(connected.is_err());
    assert!(
        NodeIdentityReservation::exact(assigned, 82).is_ok(),
        "a failed authentication must drop its provisional admission"
    );
}

#[test]
fn dropping_a_dynamic_attempt_rolls_back_callback_admission() {
    let assigned = NodeName::parse("cancel-rollback-assigned@127.0.0.1").unwrap();
    let client = DistClient::dynamic("127.0.0.1", "cancel-rollback").unwrap();
    let (admission, pending) = client.dynamic_name_admission();
    let admission = admission.expect("dynamic clients install admission");
    admission(&assigned, 92).expect("the exact pair starts free");
    assert!(NodeIdentityReservation::exact(assigned.clone(), 92).is_err());

    drop(admission);
    drop(pending);
    assert!(
        NodeIdentityReservation::exact(assigned, 92).is_ok(),
        "dropping a cancelled attempt must release its pending reservation"
    );
}

#[tokio::test]
async fn cancelling_a_timed_out_dynamic_connect_after_admission_rolls_back() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn frame2(body: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(body.len() + 2);
        frame.extend_from_slice(&(body.len() as u16).to_be_bytes());
        frame.extend_from_slice(body);
        frame
    }

    let assigned = NodeName::parse("timeout-assigned@127.0.0.1").unwrap();
    let peer_node = NodeName::parse("timeout-assigner@127.0.0.1").unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (reply_seen_tx, reply_seen_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn({
        let assigned = assigned.clone();
        let peer_node = peer_node.clone();
        async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut length = [0; 2];
            stream.read_exact(&mut length).await.unwrap();
            let mut name = vec![0; u16::from_be_bytes(length) as usize];
            stream.read_exact(&mut name).await.unwrap();

            let mut named = Vec::new();
            named.push(b's');
            named.extend_from_slice(b"named:");
            named.extend_from_slice(&(assigned.as_str().len() as u16).to_be_bytes());
            named.extend_from_slice(assigned.as_str().as_bytes());
            named.extend_from_slice(&122u32.to_be_bytes());
            stream.write_all(&frame2(&named)).await.unwrap();

            let mut challenge = Vec::new();
            challenge.push(b'N');
            challenge.extend_from_slice(&DFlags::default().bits().to_be_bytes());
            challenge.extend_from_slice(&12345u32.to_be_bytes());
            challenge.extend_from_slice(&121u32.to_be_bytes());
            challenge.extend_from_slice(&(peer_node.as_str().len() as u16).to_be_bytes());
            challenge.extend_from_slice(peer_node.as_str().as_bytes());
            stream.write_all(&frame2(&challenge)).await.unwrap();

            stream.read_exact(&mut length).await.unwrap();
            let mut reply = vec![0; u16::from_be_bytes(length) as usize];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply.first(), Some(&b'r'));
            let _ = reply_seen_tx.send(());
            let _ = release_rx.await;
        }
    });
    let client = DistClient::dynamic("127.0.0.1", "timeout-cancellation").unwrap();
    let (_domain, owner) = dynamic_identity_owner();
    let mut connect = Box::pin(client.connect_peer_at_for_adoption(&peer_node, address, &owner));

    tokio::select! {
        result = &mut connect => {
            match result {
                Ok(_) => panic!("the scripted peer must not complete authentication"),
                Err(error) => panic!("the connection ended before cancellation: {error}"),
            }
        }
        result = reply_seen_rx => result.unwrap(),
    }
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(25), &mut connect)
            .await
            .is_err(),
        "the scripted peer deliberately withholds the challenge acknowledgement"
    );
    drop(connect);
    assert!(
        NodeIdentityReservation::exact(assigned, 122).is_ok(),
        "dropping the timed-out connect future must release its admitted pair"
    );

    let _ = release_tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn retained_inbound_refusal_preserves_head_suffix_and_admission_receipt() {
    use std::time::Duration;

    let (mut peer, server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("unlink-target-client@127.0.0.1", 1);
    domain.set_node_table_gc_delay(Some(0));
    let local = domain.mint_pid(51, 0).unwrap();
    let remote = ErlPid::new(Atom::known("server@127.0.0.1"), 52, 0, 2);
    let (inbox, receiver) = DistInbox::new_in_domain(domain.clone());
    let unbound = peer
        .route_events_to_inbox(vec![DistEvent::Tick], &inbox, &atom_table)
        .await
        .err()
        .expect("unbound connection refuses its first source");
    assert!(matches!(unbound.error, DistError::InboundOwnerUnbound));
    assert_eq!(unbound.unadmitted_events.len(), 1);
    assert!(peer.retained_decoded.is_none());
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();
    super::INBOUND_PRECOMMIT_RESERVATION_REFUSAL.with(|fault| fault.set(true));
    let failure = peer
        .route_events_to_inbox(
            vec![
                DistEvent::Message(Box::new(DistMessage::Link {
                    from: remote.clone(),
                    to: local.to_erly(),
                })),
                DistEvent::Message(Box::new(DistMessage::UnlinkId {
                    id: 0,
                    from: remote.clone(),
                    to: local.to_erly(),
                })),
            ],
            &inbox,
            &atom_table,
        )
        .await
        .err()
        .expect("typed precommit refusal");
    assert!(matches!(failure.error, DistError::InboundStorageCapacity));
    assert!(failure.unadmitted_events.is_empty());
    assert!(receiver.drain().is_empty());
    assert!(peer.dist_links.is_empty());
    assert!(peer.retained_head.is_some());
    assert_eq!(peer.retained_decoded.as_ref().unwrap().len(), 1);
    assert!(peer.retained_projection.as_ref().unwrap().event.is_some());

    let (other_inbox, other_receiver) = DistInbox::new_in_domain(VmIdentityDomain::new());
    assert!(matches!(
        peer.bind_inbound_domain(other_inbox.identity_domain()),
        Err(DistError::InboundDestinationChanged)
    ));
    let wrong_vm = peer
        .route_events_to_inbox(Vec::new(), &other_inbox, &atom_table)
        .await
        .err()
        .expect("wrong destination cannot publish a prepared event");
    assert!(matches!(
        wrong_vm.error,
        DistError::InboundDestinationChanged
    ));
    assert!(other_receiver.drain().is_empty());
    assert!(peer.retained_projection.as_ref().unwrap().event.is_some());

    let rejected = peer
        .route_events_to_inbox(vec![DistEvent::Tick], &inbox, &atom_table)
        .await
        .err()
        .expect("incoming batch returned intact");
    assert!(matches!(rejected.error, DistError::InboundBatchPending));
    assert!(matches!(
        rejected.unadmitted_events.as_slice(),
        [DistEvent::Tick]
    ));
    assert!(
        peer.poll_events(Duration::from_secs(1))
            .await
            .unwrap()
            .is_empty()
    );
    let outcome = peer
        .retry_decoded_events_to_inbox(&inbox, &atom_table)
        .await
        .unwrap();
    assert_eq!(outcome.routed, 2);
    assert!(outcome.closed.is_none());
    assert!(peer.retained_head.is_none());
    assert!(peer.retained_decoded.is_none());
    assert!(peer.retained_projection.is_none());
    assert!(peer.dist_links.is_empty());
    let events = receiver.drain();
    assert!(matches!(
        events.as_slice(),
        [
            DreamDistEvent::Link { .. },
            DreamDistEvent::Unlink { id: 0, .. }
        ]
    ));
    let known = domain.snapshot_node_entries(|_| {}).unwrap();
    assert_eq!(known.len(), 2);
    let local_node = domain.wire_identity().node().as_atom().clone();
    assert!(known.iter().any(|entry| entry.node == local_node));
    assert!(known.iter().any(|entry| entry.node == *remote.node()));
    assert!(known.iter().all(|entry| entry.connected.is_none()));
    drop(events);
    let remaining = domain.snapshot_node_entries(|_| {}).unwrap();
    assert_eq!(
        remaining.len(),
        1,
        "only canonical local membership remains"
    );
    assert_eq!(remaining[0].node, local_node);
    assert!(remaining[0].connected.is_none());
    drop(server_connection);
}

// The scheduler-inbox route owns the complete modern unlink response. It
// retires connection relationship state, publishes one process event, and
// emits one wire acknowledgement without a later process-side duplicate.
#[tokio::test]
async fn scheduler_inbox_unlink_retires_pair_and_emits_one_ack() {
    use std::time::Duration;

    let (mut peer, mut server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("unlink-ack-once-client@127.0.0.1", 1);
    let local = domain.mint_pid(11, 0).unwrap();
    let remote = ErlPid::new(Atom::known("server@127.0.0.1"), 22, 0, 2);
    peer.dist_links.insert(local.clone(), remote.clone());
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();

    let outcome = peer
        .route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::UnlinkId {
                id: 37,
                from: remote.clone(),
                to: local.to_erly(),
            }))],
            &inbox,
            &atom_table,
        )
        .await
        .expect("route one scheduler-inbox unlink");

    assert_eq!(outcome.routed, 1);
    assert!(!peer.dist_links.contains(&local, &remote));
    assert!(matches!(
        receiver.drain().as_slice(),
        [DreamDistEvent::Unlink { to, from, id }]
            if to == &local && from.to_erly() == remote && *id == 37
    ));

    let mut messages = Vec::new();
    for _ in 0..8 {
        for event in server_connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll unlink acknowledgement")
        {
            if let DistEvent::Message(message) = event {
                messages.push(*message);
            }
        }
        if !messages.is_empty() {
            break;
        }
    }
    assert!(matches!(
        messages.as_slice(),
        [DistMessage::UnlinkIdAck { id, from, to }]
            if *id == 37 && from == &local.to_erly() && to == &remote
    ));

    let duplicate = server_connection
        .poll_with_timeout(Duration::from_millis(250))
        .await
        .expect("poll for a duplicate unlink acknowledgement")
        .into_iter()
        .any(|event| matches!(event, DistEvent::Message(_)));
    assert!(
        !duplicate,
        "one inbound unlink emits exactly one acknowledgement"
    );
}

// A link-propagated exit from the remote end is the last signal of that link:
// OTP deletes the distribution-entry link when the receiver handles it, so a
// trapping local process must not leave a dead pair behind for the lifetime of
// the connection. A direct exit/2 is not a link signal and removes nothing.
#[tokio::test]
async fn inbound_link_exit_retires_the_pair_but_exit2_does_not() {
    let (mut peer, _server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("link-exit-client@127.0.0.1", 1);
    let local = domain.mint_pid(11, 0).unwrap();
    let linked = ErlPid::new(Atom::known("server@127.0.0.1"), 22, 0, 2);
    let direct = ErlPid::new(Atom::known("server@127.0.0.1"), 23, 0, 2);
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();
    let reason = EtfTerm::Atom(Atom::known("boom"));

    let link = |from: &ErlPid| {
        DistEvent::Message(Box::new(DistMessage::Link {
            from: from.clone(),
            to: local.to_erly(),
        }))
    };
    peer.route_events_to_inbox(vec![link(&linked), link(&direct)], &inbox, &atom_table)
        .await
        .expect("route two inbound links");
    assert!(peer.dist_links.contains(&local, &linked));
    assert!(peer.dist_links.contains(&local, &direct));

    peer.route_events_to_inbox(
        vec![
            DistEvent::Message(Box::new(DistMessage::Exit2 {
                from: direct.clone(),
                to: local.to_erly(),
                reason: reason.clone(),
                trace_token: None,
            })),
            DistEvent::Message(Box::new(DistMessage::Exit {
                from: linked.clone(),
                to: local.to_erly(),
                reason,
                trace_token: None,
            })),
        ],
        &inbox,
        &atom_table,
    )
    .await
    .expect("route one exit2 and one link exit");

    assert!(
        !peer.dist_links.contains(&local, &linked),
        "the link exit retires its pair"
    );
    assert!(
        peer.dist_links.contains(&local, &direct),
        "exit/2 leaves the link alone"
    );
    assert_eq!(receiver.drain().len(), 4);
}

// A frame the receiver cannot represent is a fault of the carrying connection.
// It must close that connection, not leave the head retained where every later
// poll retries it and the node coordinator's routing loop errors out before it
// reaches the peers after it.
#[tokio::test]
async fn improper_spawn_argument_list_closes_only_the_carrying_peer() {
    let (mut peer, _server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("spawn-fault-client@127.0.0.1", 1);
    let server = Atom::known("server@127.0.0.1");
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();

    let outcome = peer
        .route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::SpawnRequest {
                request_id: ErlRef::new(server.clone(), 2, &[1, 0, 0]).unwrap(),
                from: ErlPid::new(server.clone(), 22, 0, 2),
                group_leader: ErlPid::new(server, 23, 0, 2),
                module: "erlang".parse().unwrap(),
                function: "display".parse().unwrap(),
                arity: 1,
                arg_list: EtfTerm::SmallInteger(1),
                options: erly_erldist::SpawnOptList::proper(Vec::new()),
                trace_token: None,
            }))],
            &inbox,
            &atom_table,
        )
        .await
        .expect("a malformed spawn request is a connection fault, not a routing error");

    assert_eq!(outcome.routed, 0);
    assert_eq!(outcome.closed, Some(NodeDownCause::BadFrame));
    assert!(receiver.drain().is_empty());
}

// OTP never refuses a control signal for output-queue state. While a large
// prepared send still owns the adapter head, the transport refuses ordinary
// enqueues; an inbound UNLINK_ID arriving then must keep the connection and
// emit its acknowledgement once the head has drained.
#[tokio::test]
async fn unlink_ack_waits_for_a_streaming_prepared_send_instead_of_closing() {
    use std::time::Duration;

    use erly_erldist::PreencodedEtfTerm;

    let (mut peer, mut server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("unlink-ack-wait-client@127.0.0.1", 1);
    let local = domain.mint_pid(11, 0).unwrap();
    let remote = ErlPid::new(Atom::known("server@127.0.0.1"), 22, 0, 2);
    peer.dist_links.insert(local.clone(), remote.clone());
    let (inbox, receiver) = DistInbox::new_in_domain(domain);
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();

    // The server stays silent, so the socket backs up and the prepared frame
    // remains installed at the adapter head.
    for _ in 0..64 {
        let payload_len = 64_u32 * 1024;
        let mut payload = Vec::with_capacity(payload_len as usize + 5);
        payload.push(109);
        payload.extend_from_slice(&payload_len.to_be_bytes());
        payload.resize(payload_len as usize + 5, 0x5a);
        let payload = PreencodedEtfTerm::try_from_chunks(vec![payload.into_boxed_slice()])
            .expect("one valid BINARY_EXT body");
        let frame = peer
            .prepare_selected_preencoded_send(PreparedDistSend::new(
                local.to_erly(),
                PreparedDistSendTarget::Pid {
                    pid: remote.clone(),
                    priority: false,
                },
                None,
                payload,
            ))
            .expect("the selected payload frames within the peer budget");
        peer.commit_selected_prepared_send(frame, None, || Ok::<_, core::convert::Infallible>(()))
            .expect("the accumulating selected path must not fail on a stalled peer");
        if peer.has_pending_selected_prepared_write() {
            break;
        }
    }
    assert!(
        peer.has_pending_selected_prepared_write(),
        "the probe must leave a prepared frame at the adapter head"
    );

    let outcome = peer
        .route_events_to_inbox(
            vec![DistEvent::Message(Box::new(DistMessage::UnlinkId {
                id: 37,
                from: remote.clone(),
                to: local.to_erly(),
            }))],
            &inbox,
            &atom_table,
        )
        .await
        .expect("route the unlink while the head streams");
    assert_eq!(outcome.routed, 1);
    assert_eq!(
        outcome.closed, None,
        "a busy output queue is not a dead connection"
    );
    assert!(matches!(
        receiver.drain().as_slice(),
        [DreamDistEvent::Unlink { id: 37, .. }]
    ));

    let mut acknowledged = false;
    for _ in 0..200 {
        for event in server_connection
            .poll_with_timeout(Duration::from_millis(20))
            .await
            .expect("the live server drains the prepared send")
        {
            if let DistEvent::Message(message) = event
                && matches!(*message, DistMessage::UnlinkIdAck { id: 37, .. })
            {
                acknowledged = true;
            }
        }
        peer.backstop_flush().expect("flush the peer");
        if acknowledged {
            break;
        }
    }
    assert!(
        acknowledged,
        "the acknowledgement follows once the head drains"
    );
}

// A peer that sends UNLINK_ID and immediately closes produces a poll batch
// carrying both the message and a `Closed` event. Routing the message tries
// to write the optimistic UNLINK_ID_ACK to the now-dead socket; that write
// fails. The failed *optimistic* ack must not abort the routing cycle -- it
// must fold into a clean ConnectionClosed so the batch's node-down is still
// reported (and, at the caller, routing for other peers is not skipped).
#[tokio::test]
async fn optimistic_unlink_ack_send_failure_folds_into_clean_nodedown() {
    let (mut peer, server_connection) = connected_test_peer().await;
    let (inbox, _rx) = DistInbox::new_in_domain(dreamvm_term::VmIdentityDomain::new());
    peer.bind_inbound_domain(inbox.identity_domain()).unwrap();
    let atom_table = Arc::new(AtomTable::default());
    let local_node: Atom = "client@127.0.0.1".parse().unwrap();
    let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
    let local = ErlPid::new(local_node, 11, 0, 0);
    let remote = ErlPid::new(remote_node, 22, 0, 0);

    // Close the server end, then drive the peer's socket until a write
    // genuinely fails (loopback RST after close), so the ack in
    // `route_events_to_inbox` is guaranteed to hit a dead transport. Bounded
    // so a still-healthy socket fails the test loudly instead of hanging.
    drop(server_connection);
    let mut broke = false;
    for _ in 0..2000 {
        if peer
            .conn
            .send(DistMessage::UnlinkIdAck {
                id: 1,
                from: local.clone(),
                to: remote.clone(),
            })
            .await
            .is_err()
        {
            broke = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    assert!(
        broke,
        "closing the server must eventually break the peer's socket writes"
    );

    // The batch a closing peer produces: an UNLINK_ID (needs an ack) followed
    // by the connection-close event. Before the fix, the ack's send error
    // propagated via `?` and this call returned `Err`, dropping the clean
    // node-down and aborting the caller's whole multi-peer routing cycle.
    let outcome = peer
        .route_events_to_inbox(
            vec![
                DistEvent::Message(Box::new(DistMessage::UnlinkId {
                    id: 7,
                    from: remote.clone(),
                    to: local.clone(),
                })),
                DistEvent::Closed {
                    reason: erly_erldist::NodeDownReason::ConnectionClosed,
                },
            ],
            &inbox,
            &atom_table,
        )
        .await
        .expect("a failed optimistic ack must not abort routing");

    assert_eq!(
        outcome.closed,
        Some(NodeDownCause::ConnectionClosed),
        "the closing peer's node-down must survive the failed optimistic ack"
    );
}

#[tokio::test]
async fn queued_remote_relationships_receive_noproc_before_established_exit_fanout() {
    use std::time::Duration;

    let (mut peer, mut server_connection) = connected_test_peer().await;
    let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
    let domain = distributed_identity("queued-client@127.0.0.1", 1);
    let local = domain.mint_pid(40, 0).unwrap();
    let queued_linker = ErlPid::new(remote_node.clone(), 51, 0, 2);
    let queued_linker_identity = DreamPid::external(queued_linker.clone());
    let established_linker = ErlPid::new(remote_node.clone(), 52, 0, 2);
    let queued_watcher = ErlPid::new(remote_node.clone(), 53, 0, 2);
    let established_watcher = ErlPid::new(remote_node.clone(), 54, 0, 2);
    let queued_ref = ErlRef::new(remote_node.clone(), 2, &[61]).unwrap();
    let queued_ref_identity = DreamRef::external(queued_ref.clone());
    let established_ref = ErlRef::new(remote_node, 2, &[62]).unwrap();
    let watched_name: Atom = "queued_name".parse().unwrap();
    peer.dist_links.insert(local.clone(), queued_linker.clone());
    peer.dist_links
        .insert(local.clone(), established_linker.clone());
    peer.dist_monitors.insert_named(
        queued_ref.clone(),
        watched_name.clone(),
        queued_watcher.clone(),
    );
    assert!(peer.dist_monitors.bind_named(&queued_ref, local.clone()));
    peer.dist_monitors.insert(
        established_ref.clone(),
        local.clone(),
        established_watcher.clone(),
    );

    assert!(
        peer.send_queued_link_noproc(&local, &queued_linker_identity)
            .await
            .unwrap()
    );
    assert!(
        peer.send_queued_monitor_noproc(&queued_ref_identity)
            .await
            .unwrap()
    );
    peer.notify_local_exit(&local, &EtfTerm::Atom("boom".parse().unwrap()), None)
        .await
        .unwrap();

    let mut messages = Vec::new();
    for _ in 0..8 {
        for event in server_connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll relationship exits")
        {
            if let DistEvent::Message(message) = event {
                messages.push(*message);
            }
        }
        if messages.len() == 4 {
            break;
        }
    }
    assert_eq!(messages.len(), 4, "one terminal control per relationship");

    // The test peer negotiates `DFlags::default()`, which includes
    // `DFLAG_EXIT_PAYLOAD`, so every reverse exit / monitor-down crosses
    // the wire as the payload variant (`DOP_PAYLOAD_EXIT` /
    // `DOP_PAYLOAD_MONITOR_P_EXIT`), not the legacy inline-reason op.
    let is_atom = |term: &EtfTerm, expected: &str| matches!(term, EtfTerm::Atom(atom) if atom.as_str() == expected);
    assert!(messages.iter().any(|message| matches!(
        message,
        DistMessage::PayloadExit { to, reason, .. }
            if to == &queued_linker && is_atom(reason, "noproc")
    )));
    assert!(messages.iter().any(|message| matches!(
        message,
        DistMessage::PayloadExit { to, reason, .. }
            if to == &established_linker && is_atom(reason, "boom")
    )));
    assert!(messages.iter().any(|message| matches!(
        message,
        DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Name(name),
            to,
            ref_,
            reason,
        } if name == &watched_name
            && to == &queued_watcher
            && ref_ == &queued_ref
            && is_atom(reason, "noproc")
    )));
    assert!(messages.iter().any(|message| matches!(
        message,
        DistMessage::PayloadMonitorPExit {
            from: MonitorTarget::Pid(target),
            to,
            ref_,
            reason,
        } if target.id() == local.to_erly().id()
            && to == &established_watcher
            && ref_ == &established_ref
            && is_atom(reason, "boom")
    )));
    assert!(peer.dist_links.is_empty());
    assert!(peer.dist_monitors.is_empty());
}

#[tokio::test]
async fn reverse_exit_fanout_preserves_link_then_monitor_wire_order() {
    use std::time::Duration;

    let (mut peer, mut server_connection) = connected_test_peer().await;
    let local = DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 80, 0, 1));
    let unrelated = DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 81, 0, 1));
    let local_wire = local.to_erly();
    let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
    let first_link = ErlPid::new(remote_node.clone(), 82, 0, 2);
    let second_link = ErlPid::new(remote_node.clone(), 83, 0, 2);
    let first_watcher = ErlPid::new(remote_node.clone(), 84, 0, 2);
    let second_watcher = ErlPid::new(remote_node.clone(), 85, 0, 2);
    let first_ref = ErlRef::new(remote_node.clone(), 2, &[86]).unwrap();
    let second_ref = ErlRef::new(remote_node, 2, &[87]).unwrap();
    let reason = EtfTerm::Atom("ordered_exit".parse().unwrap());
    let token = EtfTerm::Atom("trace_token".parse().unwrap());

    peer.dist_links.insert(local.clone(), first_link.clone());
    peer.dist_links.insert(local.clone(), second_link.clone());
    peer.dist_monitors
        .insert(first_ref.clone(), local.clone(), first_watcher.clone());
    peer.dist_monitors
        .insert(second_ref.clone(), local.clone(), second_watcher.clone());
    let unrelated_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 88, 0, 2);
    peer.dist_links
        .insert(unrelated.clone(), unrelated_remote.clone());
    let unrelated_ref = ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[89]).unwrap();
    let unrelated_watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 90, 0, 2);
    peer.dist_monitors
        .insert(unrelated_ref.clone(), unrelated.clone(), unrelated_watcher);

    peer.notify_local_exit(&local, &reason, Some(&token))
        .await
        .expect("all four reverse notifications fit on the loopback peer");

    let mut messages = Vec::new();
    for _ in 0..8 {
        for event in server_connection
            .poll_with_timeout(Duration::from_millis(250))
            .await
            .expect("poll reverse exit fanout")
        {
            if let DistEvent::Message(message) = event {
                messages.push(*message);
            }
        }
        if messages.len() == 4 {
            break;
        }
    }
    assert_eq!(messages.len(), 4, "one frame per matching relationship");
    assert!(matches!(
        &messages[0],
        DistMessage::PayloadExit { from, to, reason: actual, trace_token: Some(actual_token) }
            if from == &local_wire
                && to == &first_link
                && actual == &reason
                && actual_token == &token
    ));
    assert!(matches!(
        &messages[1],
        DistMessage::PayloadExit { from, to, reason: actual, trace_token: Some(actual_token) }
            if from == &local_wire
                && to == &second_link
                && actual == &reason
                && actual_token == &token
    ));
    assert!(matches!(
        &messages[2],
        DistMessage::PayloadMonitorPExit { from: MonitorTarget::Pid(from), to, ref_, reason: actual }
            if from == &local_wire
                && to == &first_watcher
                && ref_ == &first_ref
                && actual == &reason
    ));
    assert!(matches!(
        &messages[3],
        DistMessage::PayloadMonitorPExit { from: MonitorTarget::Pid(from), to, ref_, reason: actual }
            if from == &local_wire
                && to == &second_watcher
                && ref_ == &second_ref
                && actual == &reason
    ));
    assert!(!peer.dist_links.contains(&local, &first_link));
    assert!(!peer.dist_links.contains(&local, &second_link));
    assert!(peer.dist_links.contains(&unrelated, &unrelated_remote));
    assert!(!peer.dist_monitors.contains(&first_ref));
    assert!(!peer.dist_monitors.contains(&second_ref));
    assert!(peer.dist_monitors.contains(&unrelated_ref));
}

#[tokio::test]
async fn reverse_exit_prefix_is_observed_before_refusal_and_relationships_remain() {
    use std::time::Duration;

    let (mut peer, mut server_connection) = connected_test_peer().await;
    let local = DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 101, 0, 1));
    let first_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 102, 0, 2);
    let second_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 103, 0, 2);
    let third_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 104, 0, 2);
    let unrelated_local =
        DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 105, 0, 1));
    let unrelated_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 106, 0, 2);
    peer.dist_links.insert(local.clone(), first_remote.clone());
    peer.dist_links.insert(local.clone(), second_remote.clone());
    peer.dist_links.insert(local.clone(), third_remote.clone());
    peer.dist_links
        .insert(unrelated_local.clone(), unrelated_remote.clone());

    let first_ref = ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[107]).unwrap();
    let unrelated_ref = ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[108]).unwrap();
    let watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 109, 0, 2);
    let unrelated_watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 110, 0, 2);
    peer.dist_monitors
        .insert(first_ref.clone(), local.clone(), watcher);
    peer.dist_monitors.insert(
        unrelated_ref.clone(),
        unrelated_local.clone(),
        unrelated_watcher,
    );

    // The first reverse exit is admitted while the write buffer is empty.
    // Its frame overshoots the bounded pending-write cap; the next link exit
    // is then refused by the ordinary transport admission check.
    let reason = EtfTerm::Binary(vec![0xA7; 24 * 1024 * 1024]);
    let error = peer
        .notify_local_exit(&local, &reason, None)
        .await
        .expect_err("the second reverse exit must hit the full pending-write cap");
    assert!(matches!(
        error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        peer.pending_write_bytes() >= 16 * 1024 * 1024,
        "the first accepted frame must leave the real transport buffer over its cap"
    );

    // Read and flush until the accepted prefix reaches the peer. This confirms
    // the first frame's exact recipient and reason, while the refusal leaves
    // every relationship available for the node's ensuing peer quarantine.
    let mut observed_messages = 0;
    tokio::time::timeout(Duration::from_secs(15), async {
        while observed_messages == 0 || peer.pending_write_bytes() != 0 {
            for event in server_connection
                .poll_with_timeout(Duration::from_millis(20))
                .await
                .expect("read the accepted reverse-exit prefix")
            {
                let message = match event {
                    DistEvent::Message(message) => message,
                    DistEvent::Tick => continue,
                    other => {
                        panic!("unexpected event while reading reverse-exit prefix: {other:?}");
                    }
                };
                observed_messages += 1;
                assert_eq!(observed_messages, 1, "only the accepted prefix is emitted");
                match *message {
                    DistMessage::PayloadExit {
                        from,
                        to,
                        reason: actual_reason,
                        trace_token: None,
                    } => {
                        assert_eq!(from, local.to_erly());
                        assert_eq!(to, first_remote, "link table order selects the prefix");
                        assert_eq!(actual_reason, reason);
                    }
                    other => panic!("unexpected first reverse-exit frame: {other:?}"),
                };
            }
            peer.backstop_flush()
                .expect("advance the accepted prefix without closing the peer");
        }
    })
    .await
    .expect("the bounded prefix reaches the test peer");
    assert_eq!(observed_messages, 1);
    let trailing_events = server_connection
        .poll_with_timeout(Duration::from_millis(20))
        .await
        .expect("check for a refused suffix");
    assert!(
        trailing_events
            .into_iter()
            .all(|event| matches!(event, DistEvent::Tick)),
        "no refused reverse-exit suffix reaches the peer"
    );

    assert_eq!(peer.dist_links.len(), 4);
    assert!(peer.dist_links.contains(&local, &first_remote));
    assert!(peer.dist_links.contains(&local, &second_remote));
    assert!(peer.dist_links.contains(&local, &third_remote));
    assert!(
        peer.dist_links
            .contains(&unrelated_local, &unrelated_remote)
    );
    assert_eq!(peer.dist_monitors.len(), 2);
    assert!(peer.dist_monitors.contains(&first_ref));
    assert!(peer.dist_monitors.contains(&unrelated_ref));
}

#[tokio::test]
async fn full_plaintext_output_rejects_noproc_and_teardown_controls_atomically() {
    let (mut peer, stalled_server) = connected_test_peer().await;
    let _stalled_server = stalled_server;
    let local = DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 71, 0, 1));
    let remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 72, 0, 2);
    let remote_identity = DreamPid::external(remote.clone());
    let teardown_local =
        DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 74, 0, 1));
    let teardown_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 75, 0, 2);
    let teardown_target = DistMonitorTarget::Pid(DreamPid::external(teardown_remote.clone()));
    let teardown_ref =
        DreamRef::external(ErlRef::new("client@127.0.0.1".parse().unwrap(), 1, &[76]).unwrap());

    peer.send_monitor_p(&teardown_local, &teardown_target, teardown_ref.clone())
        .await
        .expect("the initial monitor enters the live relationship table");
    peer.send_link(
        &teardown_local,
        &DreamPid::external(teardown_remote.clone()),
    )
    .await
    .expect("the initial link enters the live relationship table");
    let second_teardown_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 79, 0, 2);
    let second_teardown_ref =
        DreamRef::external(ErlRef::new("client@127.0.0.1".parse().unwrap(), 1, &[80]).unwrap());
    let second_teardown_target =
        DistMonitorTarget::Pid(DreamPid::external(second_teardown_remote.clone()));
    peer.send_monitor_p(
        &teardown_local,
        &second_teardown_target,
        second_teardown_ref.clone(),
    )
    .await
    .expect("the second monitor enters the live relationship table");
    peer.send_link(
        &teardown_local,
        &DreamPid::external(second_teardown_remote.clone()),
    )
    .await
    .expect("the second link enters the live relationship table");
    let first_remote_watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 91, 0, 2);
    let second_remote_watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 92, 0, 2);
    let first_reverse_ref = ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[93]).unwrap();
    let second_reverse_ref = ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[94]).unwrap();
    peer.dist_monitors.insert(
        first_reverse_ref.clone(),
        teardown_local.clone(),
        first_remote_watcher,
    );
    peer.dist_monitors.insert(
        second_reverse_ref.clone(),
        teardown_local.clone(),
        second_remote_watcher,
    );

    peer.send_exit2_preencoded(
        &local,
        &remote_identity,
        EtfTerm::Binary(vec![0xA7; 24 * 1024 * 1024]),
        None,
    )
    .await
    .expect("the first control frame may overshoot the bounded queue");
    assert!(
        peer.pending_write_bytes() >= 16 * 1024 * 1024,
        "the non-reading peer must retain a queue at the transport cap"
    );

    let reverse_exit_error = peer
        .notify_local_exit(
            &teardown_local,
            &EtfTerm::Atom(Atom::known("reverse_exit")),
            None,
        )
        .await
        .expect_err("the saturated queue rejects reverse link-exit fanout");
    assert!(matches!(
        reverse_exit_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        peer.dist_links.contains(&teardown_local, &teardown_remote),
        "a rejected reverse exit leaves the exact link for connection teardown"
    );
    assert!(
        peer.dist_links
            .contains(&teardown_local, &second_teardown_remote)
    );
    assert!(peer.dist_monitors.contains(&first_reverse_ref));
    assert!(peer.dist_monitors.contains(&second_reverse_ref));

    peer.dist_links.insert(local.clone(), remote.clone());
    let link_error = peer
        .send_queued_link_noproc(&local, &remote_identity)
        .await
        .expect_err("the saturated queue rejects the noproc frame");
    assert!(matches!(
        link_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        !peer.dist_links.contains(&local, &remote),
        "the exact queued link is retired before the uncertain write"
    );

    let monitor_ref =
        DreamRef::external(ErlRef::new("server@127.0.0.1".parse().unwrap(), 2, &[73]).unwrap());
    peer.dist_monitors
        .insert(monitor_ref.to_erly(), local, remote);
    let monitor_error = peer
        .send_queued_monitor_noproc(&monitor_ref)
        .await
        .expect_err("the saturated queue rejects the monitor noproc frame");
    assert!(matches!(
        monitor_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        !peer.dist_monitors.contains(&monitor_ref.to_erly()),
        "the exact queued monitor is retired before the uncertain write"
    );
    assert!(peer.dist_monitors.contains(&first_reverse_ref));
    assert!(peer.dist_monitors.contains(&second_reverse_ref));
    assert_eq!(
        peer.dist_monitors.len(),
        2,
        "unrelated monitors remain recorded"
    );

    let demonitor_error = peer
        .send_demonitor_p_target(&teardown_local, &teardown_target, &teardown_ref)
        .await
        .expect_err("the saturated queue rejects the demonitor frame");
    assert!(matches!(
        demonitor_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        peer.local_monitors.contains(&teardown_ref),
        "a rejected demonitor leaves the relationship for connection teardown"
    );

    let unlink_error = peer
        .send_unlink(
            77,
            &teardown_local,
            &DreamPid::external(teardown_remote.clone()),
        )
        .await
        .expect_err("the saturated queue rejects the unlink frame");
    assert!(matches!(
        unlink_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        peer.dist_links.contains(&teardown_local, &teardown_remote),
        "a rejected unlink leaves the relationship for connection teardown"
    );

    let setup_local =
        DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 78, 0, 1));
    let setup_remote = ErlPid::new("server@127.0.0.1".parse().unwrap(), 79, 0, 2);
    let setup_target = DistMonitorTarget::Pid(DreamPid::external(setup_remote.clone()));
    let setup_ref =
        DreamRef::external(ErlRef::new("client@127.0.0.1".parse().unwrap(), 1, &[83]).unwrap());
    let monitor_error = peer
        .send_monitor_p(&setup_local, &setup_target, setup_ref.clone())
        .await
        .expect_err("the saturated queue rejects new monitor setup");
    assert!(matches!(
        monitor_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        !peer.local_monitors.contains(&setup_ref),
        "a rejected monitor setup never becomes connection state"
    );

    let link_error = peer
        .send_link(&setup_local, &DreamPid::external(setup_remote.clone()))
        .await
        .expect_err("the saturated queue rejects new link setup");
    assert!(matches!(
        link_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        !peer.dist_links.contains(&setup_local, &setup_remote),
        "a rejected link setup never becomes connection state"
    );

    let cleanup_requester =
        DreamPid::external(ErlPid::new("client@127.0.0.1".parse().unwrap(), 81, 0, 1));
    let cleanup_child =
        DreamPid::external(ErlPid::new("server@127.0.0.1".parse().unwrap(), 82, 0, 2));
    peer.bind_spawn_reply_link(&cleanup_requester, &cleanup_child);

    let cleanup_error = peer
        .send_spawn_link_exit_owned(
            &cleanup_requester,
            &cleanup_child,
            OwnedTerm::portable_atom(Atom::known("abandoned")),
        )
        .await
        .expect_err("the saturated queue rejects spawn-link cleanup");
    assert!(matches!(
        cleanup_error,
        DistError::Connection(erly_erldist_tokio::DistTokioError::WriteBufferFull { .. })
    ));
    assert!(
        !peer
            .dist_links
            .contains(&cleanup_requester, &cleanup_child.to_erly()),
        "rejected spawn-link cleanup retires the exact confirmed link"
    );
}

#[test]
fn dynamic_client_requests_a_hidden_peer_assigned_name() {
    let client = DistClient::dynamic("local.test", "cookie").expect("dynamic host identity parses");

    assert_eq!(client.local_node_name().as_str(), "undefined@local.test");
    assert_eq!(client.local_creation(), 0);
    assert!(client.requests_dynamic_name());
    assert!(!client.identity.dflags.contains(DFlag::Published));
}

#[tokio::test]
async fn monitor_exit_requires_the_recorded_watcher_before_retiring_channel() {
    // The VM owns its current incarnation before distribution peers and
    // external identities can retain leases for that visible pair.
    let domain = distributed_identity("monitor-exit-client@127.0.0.1", 1);
    let (mut peer, _server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let local_node: Atom = "monitor-exit-client@127.0.0.1".parse().unwrap();
    let remote_node: Atom = "server@127.0.0.1".parse().unwrap();
    let expected_watcher = ErlPid::new(local_node.clone(), 41, 0, 1);
    let wrong_watcher = ErlPid::new(local_node.clone(), 42, 0, 1);
    let remote_target = ErlPid::new(remote_node, 7, 0, 2);
    let ref_ = ErlRef::new(local_node, 1, &[99]).unwrap();
    let reason = EtfTerm::Atom("normal".parse().unwrap());
    let canonical_ref = domain.classify_ref(ref_.clone(), None).unwrap();
    let canonical_watcher = domain.classify_pid(expected_watcher.clone(), None).unwrap();
    assert!(canonical_ref.local_parts(&domain).is_some());
    assert!(canonical_watcher.local_parts(&domain).is_some());
    let canonical_target = DreamPid::external(remote_target.clone());
    peer.record_local_channel_monitor(canonical_ref.clone(), canonical_watcher, canonical_target);

    let (tx, rx) = DistInbox::new_in_domain(domain);
    peer.bind_inbound_domain(tx.identity_domain()).unwrap();
    peer.route_events_to_inbox(
        vec![DistEvent::Message(Box::new(DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(remote_target.clone()),
            to: wrong_watcher.clone(),
            ref_: ref_.clone(),
            reason: reason.clone(),
        }))],
        &tx,
        &atom_table,
    )
    .await
    .unwrap();
    assert!(
        peer.local_monitors.contains(&canonical_ref),
        "a ref hit for another watcher must not consume the channel monitor"
    );
    assert!(matches!(
        rx.drain().as_slice(),
        [DreamDistEvent::MonitorPExit {
            recipient: DistMonitorRecipient::Process(pid),
            ..
        }] if pid.to_erly().id() == wrong_watcher.id()
    ));

    peer.route_events_to_inbox(
        vec![DistEvent::Message(Box::new(DistMessage::MonitorPExit {
            from: MonitorTarget::Pid(remote_target),
            to: expected_watcher,
            ref_: ref_.clone(),
            reason,
        }))],
        &tx,
        &atom_table,
    )
    .await
    .unwrap();
    assert!(matches!(
        rx.drain().as_slice(),
        [DreamDistEvent::MonitorPExit {
            recipient: DistMonitorRecipient::ChannelAlias,
            ref_: event_ref,
            ..
        }] if event_ref.local_parts(tx.identity_domain()).is_some()
            && event_ref.ids() == [99, 0, 0]
    ));
    assert!(
        !peer.local_monitors.contains(&canonical_ref),
        "the matching later completion retires the channel monitor exactly once"
    );
}

#[tokio::test]
async fn channel_monitor_send_and_rollback_preserve_process_monitors() {
    use std::time::Duration;

    let (mut peer, mut remote) = connected_test_peer().await;
    let local_node = Atom::known("client@127.0.0.1");
    let remote_node = Atom::known("server@127.0.0.1");
    let process_watcher = DreamPid::external(ErlPid::new(local_node.clone(), 91, 0, 1));
    let channel_watcher = DreamPid::external(ErlPid::new(local_node.clone(), 92, 0, 1));
    let remote_target = DreamPid::external(ErlPid::new(remote_node, 93, 0, 2));
    let process_ref = DreamRef::external(
        ErlRef::new(local_node.clone(), 3, &[94]).expect("valid process monitor ref"),
    );
    let channel_ref =
        DreamRef::external(ErlRef::new(local_node, 3, &[95]).expect("valid channel monitor ref"));

    peer.send_monitor_p(
        &process_watcher,
        &DistMonitorTarget::Pid(remote_target.clone()),
        process_ref.clone(),
    )
    .await
    .expect("the process monitor is sent and recorded");
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::MonitorP { from, to, ref_ }
            if from == process_watcher.to_erly()
                && to == MonitorTarget::Pid(remote_target.to_erly())
                && ref_ == process_ref.to_erly()
    ));

    peer.send_channel_monitor_p(
        &channel_watcher,
        &OffVmRemoteChannelTarget::Pid(remote_target.clone()),
        channel_ref.clone(),
    )
    .await
    .expect("the channel monitor is sent and recorded");
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::MonitorP { from, to, ref_ }
            if from == channel_watcher.to_erly()
                && to == MonitorTarget::Pid(remote_target.to_erly())
                && ref_ == channel_ref.to_erly()
    ));
    assert!(matches!(
        peer.local_monitors.entry(&channel_ref),
        Some(DistLocalMonitorEntry {
            recipient: DistLocalMonitorRecipient::ChannelAlias { wire_watcher },
            wire_target: MonitorTarget::Pid(target),
            ..
        }) if wire_watcher == &channel_watcher && target == &remote_target.to_erly()
    ));

    assert!(
        peer.rollback_channel_monitor_p(&channel_ref)
            .await
            .expect("the channel monitor rollback is sent")
    );
    assert!(matches!(
        next_test_message(&mut remote).await,
        DistMessage::DemonitorP { from, to, ref_ }
            if from == channel_watcher.to_erly()
                && to == MonitorTarget::Pid(remote_target.to_erly())
                && ref_ == channel_ref.to_erly()
    ));
    assert!(!peer.local_monitors.contains(&channel_ref));
    assert!(matches!(
        peer.local_monitors.entry(&process_ref),
        Some(DistLocalMonitorEntry {
            recipient: DistLocalMonitorRecipient::Process(watcher),
            wire_target: MonitorTarget::Pid(target),
            ..
        }) if watcher == &process_watcher && target == &remote_target.to_erly()
    ));

    assert!(
        !peer
            .rollback_channel_monitor_p(&channel_ref)
            .await
            .expect("an absent channel ref is a no-op")
    );
    assert!(
        !peer
            .rollback_channel_monitor_p(&process_ref)
            .await
            .expect("a process-owned ref is not a channel rollback")
    );
    assert!(peer.local_monitors.contains(&process_ref));
    assert!(
        remote
            .poll_with_timeout(Duration::from_millis(50))
            .await
            .expect("poll for an unexpected repeated demonitor")
            .is_empty()
    );
}

/// The advertised handshake flags must include every bit OTP 26+ marks
/// mandatory.  `DFLAG_DIST_MANDATORY = DFLAG_DIST_MANDATORY_25 |
/// DFLAG_DIST_MANDATORY_26`; the OTP-26 additions are `DFLAG_V4_NC` and
/// `DFLAG_UNLINK_ID`.  An OTP 26+ node rejects an initiator missing any
/// mandatory bit.
#[test]
fn default_dflags_includes_otp26_mandatory_flags() {
    let flags = default_dflags(false);
    assert!(
        flags.contains(DFlag::V4Nc),
        "DFLAG_V4_NC is mandatory in OTP 26+; the pinned OTP 29.0.5 node \
         rejects an initiator that omits it"
    );
    assert!(
        flags.contains(DFlag::UnlinkId),
        "DFLAG_UNLINK_ID is mandatory in OTP 26+"
    );
    assert!(
        flags.contains(DFlag::BigCreation),
        "DFLAG_BIG_CREATION is mandatory (OTP 25 set)"
    );
}

/// DREAM's OTP-29 I/O servers implement the modern encoded request
/// protocol. Peers must not downgrade remote-shell requests to the legacy
/// tuple shape by treating DREAM as a pre-R16 node.
#[test]
fn default_dflags_includes_unicode_io() {
    for published in [false, true] {
        assert!(
            default_dflags(published).contains(DFlag::UnicodeIo),
            "DFLAG_UNICODE_IO must be advertised in hidden and published modes"
        );
    }
}

/// The hidden default never advertises `DFLAG_PUBLISHED`; passing
/// `published = true` adds exactly that
/// bit and leaves the mandatory set intact.
#[test]
fn default_dflags_published_toggle() {
    let hidden = default_dflags(false);
    assert!(
        !hidden.contains(DFlag::Published),
        "hidden default must not advertise DFLAG_PUBLISHED"
    );
    let visible = default_dflags(true);
    assert!(
        visible.contains(DFlag::Published),
        "published = true must advertise DFLAG_PUBLISHED for visible-node mode"
    );
    assert!(
        visible.contains(DFlag::V4Nc) && visible.contains(DFlag::UnlinkId),
        "toggling Published must not drop the mandatory OTP-26 flags"
    );
}

/// `DFLAG_FRAGMENTS` (0x800000) must be in the advertised handshake flags so
/// that DREAM negotiates send-side fragmentation with every peer.  Without it:
///
/// 1. OTP will not send fragmented messages to DREAM (a peer that has not
///    advertised the flag must not receive `DIST_FRAG_HEADER`/`DIST_FRAG_CONT`
///    frames per `erl_dist_protocol.md`).
/// 2. erly's `Connection::send()` will not fragment DREAM's own outbound
///    payloads, silently dropping large Phoenix Presence state replication
///    messages that exceed `ERTS_DIST_FRAGMENT_SIZE` (64 KiB).
///
/// OTP reference: `erts/emulator/beam/dist.h:DFLAG_FRAGMENTS = 0x800000`.
#[test]
fn default_dflags_includes_fragments() {
    let flags = default_dflags(false);
    assert!(
        flags.contains(DFlag::Fragments),
        "DFLAG_FRAGMENTS must be advertised; large messages (>64 KiB) are \
         silently dropped without it"
    );
    // published = true must also carry the flag (the flag is connection-level,
    // not visibility-level).
    let visible = default_dflags(true);
    assert!(
        visible.contains(DFlag::Fragments),
        "DFLAG_FRAGMENTS must be present regardless of the Published toggle"
    );
}

/// `DFLAG_ALTACT_SIG` (`0x20 << 32`, bit 37) must be in the advertised
/// handshake flags so that OTP-28+ peers use `DOP_ALTACT_SIG_SEND` (op 37)
/// for alias-targeted and priority signals.  Without it, an OTP 28+ peer
/// falls back to the legacy `ALIAS_SEND` (op 33); with it, every
/// `gen_server:call` reply and priority send arrives via op 37.
#[test]
fn default_dflags_includes_altact_sig() {
    let flags = default_dflags(false);
    assert!(
        flags.contains(DFlag::AltactSig),
        "DFLAG_ALTACT_SIG must be advertised; without it OTP 28+ peers fall \
         back to DOP_ALIAS_SEND (op 33) for gen_server:call replies, bypassing \
         the DOP_ALTACT_SIG_SEND routing path"
    );
    let visible = default_dflags(true);
    assert!(
        visible.contains(DFlag::AltactSig),
        "DFLAG_ALTACT_SIG must be present regardless of the Published toggle"
    );
}

/// `default_dflags` must advertise `DFLAG_DIST_MONITOR` (0x08) and
/// `DFLAG_DIST_MONITOR_NAME` (0x20).
///
/// Without them a real BEAM peer's `erts_dsig_send_monitor` and
/// `erts_dsig_send_m_exit` take the
/// `~ctx->dflags & (DFLAG_DIST_MONITOR | DFLAG_DIST_MONITOR_NAME)` early
/// return: it skips `DOP_MONITOR_P` / `DOP_MONITOR_P_EXIT` entirely and
/// "reduce[s] this monitor to only supervise the connection", so a
/// cross-node `monitor/2` never receives its `DOWN` until nodedown. Both
/// flags are in OTP's `DFLAG_DIST_HOPEFULLY` and thus the
/// `DFLAG_DIST_DEFAULT` every stock node advertises. DREAM-to-DREAM masked
/// this because DREAM's own monitor send does not gate on the flag.
#[test]
fn default_dflags_includes_dist_monitor() {
    for published in [false, true] {
        let flags = default_dflags(published);
        assert!(
            flags.contains(DFlag::DistMonitor),
            "DFLAG_DIST_MONITOR must be advertised (published={published}); without \
             it an OTP peer never sends DOP_MONITOR_P / DOP_MONITOR_P_EXIT and a \
             cross-node monitor DOWN is silently dropped"
        );
        assert!(
            flags.contains(DFlag::DistMonitorName),
            "DFLAG_DIST_MONITOR_NAME must be advertised (published={published}) for \
             name-target cross-node monitors"
        );
    }
}

/// A small message (payload < `FRAGMENT_SIZE`) must encode as a single
/// length-prefixed frame, not a fragment sequence.
///
/// This verifies that erly's `Connection::send()` -- which the DREAM send
/// path delegates to -- does not fragment when the payload fits in one frame.
/// The threshold is `ERTS_DIST_FRAGMENT_SIZE` = 64 KiB
/// (`erts/emulator/beam/dist.h`).
#[test]
fn small_message_encodes_as_single_frame() {
    use erly_erldist::{Connection, DFlags, DistMessage, FRAGMENT_SIZE};

    // Negotiate with DFLAG_FRAGMENTS + DFLAG_DIST_HDR_ATOM_CACHE so the
    // atom-cache path (which is what DREAM negotiates) is exercised.
    let flags = DFlags::default();
    assert!(
        flags.contains(DFlag::Fragments),
        "DFlags::default() must include DFLAG_FRAGMENTS for this test"
    );
    let mut conn = Connection::establish(flags, 1, 1);

    // Build a binary payload just under the fragment threshold (no trailing
    // ETF terms, so the encoded body is dominated by the binary literal).
    let small_payload = erly_etf::Term::Binary(vec![0u8; FRAGMENT_SIZE / 2]);
    let to_pid = erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
        1,
        0,
        1,
    );

    let frames = conn
        .send(DistMessage::Send {
            to: to_pid,
            message: small_payload,
            trace_token: None,
        })
        .expect("encode must succeed");

    // A single frame: the output bytes start with a 4-byte length prefix
    // and the entire payload fits in it.  Two or more frames would indicate
    // unintended fragmentation.
    let total_len = frames.len();
    let declared_len = u32::from_be_bytes(frames[..4].try_into().unwrap()) as usize;
    assert_eq!(
        total_len,
        4 + declared_len,
        "small message must produce exactly one length-prefixed frame; \
         got {} bytes where declared body is {} bytes",
        total_len,
        declared_len
    );
}

/// A large message (payload > `FRAGMENT_SIZE`) must be split into a
/// `DIST_FRAG_HEADER` frame followed by one or more `DIST_FRAG_CONT` frames.
/// The peer's inbound reassembly must recover the original message.
///
/// This exercises the full send-side -> receive-side fragmentation round-trip
/// at the erly `Connection` layer, which is what DREAM's send path delegates
/// to once `DFLAG_FRAGMENTS` is negotiated.
///
/// OTP wire format reference:
/// - `DIST_FRAG_HEADER` (`'E'`, 69): first fragment, carries atom-cache header
/// - `DIST_FRAG_CONT` (`'F'`, 70): continuation fragments
/// - `ERTS_DIST_FRAGMENT_SIZE` = 64 KiB
#[test]
fn large_message_fragments_and_reassembles() {
    use erly_erldist::{Connection, DFlags, DistEvent, DistMessage};

    let flags = DFlags::default();
    let mut sender = Connection::establish(flags, 1, 1);
    let mut receiver = Connection::establish(flags, 1, 1);

    // 200 KiB binary -- well above the 64 KiB threshold; must produce
    // at least 4 fragments (ceil(200 KiB / 64 KiB) = 4, accounting for
    // the atom-cache header overhead in the first fragment).
    let large_payload = erly_etf::Term::Binary(vec![0xAAu8; 200 * 1024]);
    let to_pid = erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
        42,
        0,
        1,
    );

    let wire_bytes = sender
        .send(DistMessage::Send {
            to: to_pid.clone(),
            message: large_payload.clone(),
            trace_token: None,
        })
        .expect("large encode must succeed");

    // Verify more than one length-prefixed frame was produced.
    let mut remaining = wire_bytes.as_slice();
    let mut frame_count = 0usize;
    while remaining.len() >= 4 {
        let declared = u32::from_be_bytes(remaining[..4].try_into().unwrap()) as usize;
        assert!(
            remaining.len() >= 4 + declared,
            "frame {frame_count}: declared body {declared} > remaining bytes"
        );
        frame_count += 1;
        remaining = &remaining[4 + declared..];
    }
    assert!(
        frame_count > 1,
        "200 KiB payload must produce multiple frames (FRAG_HEADER + FRAG_CONT); \
         got {frame_count}"
    );
    // The fragment threshold is 64 KiB; ceil(200 KiB / 64 KiB) = 4 fragments
    // (the atom-cache header takes a small slice of the first chunk, so the
    // fourth fragment may carry the tail).
    assert!(
        frame_count >= 4,
        "200 KiB payload must produce >= 4 fragments; got {frame_count}"
    );

    // Feed all wire bytes into the receiver; it must reassemble and deliver
    // exactly one DistEvent::Message.
    let events = receiver.feed_bytes(&wire_bytes);
    let messages: Vec<_> = events
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::Message(m) => Some(*m),
            _ => None,
        })
        .collect();

    assert_eq!(
        messages.len(),
        1,
        "reassembled fragment sequence must yield exactly one message"
    );

    match &messages[0] {
        DistMessage::Send { to, message, .. } => {
            assert_eq!(to.id(), to_pid.id(), "reassembled pid id must match");
            match message {
                erly_etf::Term::Binary(bytes) => {
                    assert_eq!(
                        bytes.len(),
                        200 * 1024,
                        "reassembled binary must have the original length"
                    );
                    assert!(
                        bytes.iter().all(|&b| b == 0xAA),
                        "reassembled binary content must be intact"
                    );
                }
                other => panic!("expected Binary payload; got {other:?}"),
            }
        }
        other => panic!("expected DistMessage::Send; got {other:?}"),
    }
}

/// Two large messages sent on the same connection must carry distinct
/// `seq_id` values so a receiver with both in-flight can reassemble them
/// independently.
///
/// OTP uses the sender PID as the sequence id; erly uses a monotonically
/// incrementing u64 counter, which gives the same uniqueness guarantee
/// within a connection lifetime. Per the distribution protocol, the
/// `SequenceId` identifies the sequence of fragments that make up a single
/// message.
#[test]
fn two_large_messages_have_distinct_seq_ids() {
    use erly_erldist::{Connection, DFlags, DistMessage, FRAGMENT_SIZE};

    let flags = DFlags::default();
    let mut conn = Connection::establish(flags, 1, 1);

    let large_payload = erly_etf::Term::Binary(vec![0xBBu8; FRAGMENT_SIZE + 1]);
    let to_pid = erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"test@localhost").unwrap(),
        7,
        0,
        1,
    );

    let make_msg = || DistMessage::Send {
        to: to_pid.clone(),
        message: large_payload.clone(),
        trace_token: None,
    };

    let wire_a = conn.send(make_msg()).expect("first encode must succeed");
    let wire_b = conn.send(make_msg()).expect("second encode must succeed");

    // Extract the seq_id from the first fragment of each message.
    // Frame layout: 4 bytes length + 1 byte VERSION_MAGIC + 1 byte tag +
    //               8 bytes seq_id + 8 bytes frag_id + body.
    // The tag is 'E' (69, DIST_FRAG_HEADER) for the first frame.
    fn extract_seq_id(wire: &[u8]) -> u64 {
        // Skip the 4-byte length prefix and the 2-byte [VERSION_MAGIC, tag].
        assert!(wire.len() >= 4 + 2 + 8, "wire too short to contain seq_id");
        u64::from_be_bytes(wire[6..14].try_into().unwrap())
    }

    let seq_a = extract_seq_id(&wire_a);
    let seq_b = extract_seq_id(&wire_b);
    assert_ne!(
        seq_a, seq_b,
        "two large messages must have distinct seq_ids; \
         both were {seq_a}"
    );
}

// -----------------------------------------------------------------------
// DFLAG_ALIAS (op 33 / DOP_ALIAS_SEND)
//
// Verify that:
//   1. DFLAG_ALIAS is present in default_dflags (both hidden and visible).
//   2. AliasSend round-trips through erly's Connection codec.
//
// OTP citation: dist.h DFLAG_ALIAS = 0x8_0000_0000 (bit 35);
//   `erts_dsig_send_msg`'s `is_external_ref(remote)` emit branch.
// -----------------------------------------------------------------------

/// `DFLAG_ALIAS` must appear in the advertised handshake flags.
///
/// Without it, an OTP-24+ peer will not recognise the `DOP_ALIAS_SEND`
/// (op 33) opcode path and `gen_server:call` / `rpc:call` alias-based
/// replies from BEAM peers will be silently lost.
///
/// OTP reference: `dist.h: DFLAG_ALIAS = 0x8_0000_0000`.
#[test]
fn default_dflags_includes_alias() {
    let hidden = default_dflags(false);
    assert!(
        hidden.contains(DFlag::Alias),
        "DFLAG_ALIAS must be advertised (hidden) -- \
         required for DOP_ALIAS_SEND delivery (gen_server:call replies)"
    );
    let visible = default_dflags(true);
    assert!(
        visible.contains(DFlag::Alias),
        "DFLAG_ALIAS must be advertised (visible) -- \
         toggling Published must not drop the Alias flag"
    );
}

/// `AliasSend` encodes to a single frame and decodes back to the same
/// `DistMessage::AliasSend` with the original alias ref and payload intact.
///
/// This verifies the erly wire codec is correctly wired: DistMessage::AliasSend
/// round-trips through Connection::send + Connection::feed_bytes without mutation.
///
/// OTP wire shape (op 33): `{33, FromPid, AliasRef}` + ETF payload.
#[test]
fn alias_send_encodes_and_decodes() {
    use erly_erldist::{Connection, DFlags, DistEvent, DistMessage};
    use erly_symbols::{Atom, Pid, Ref};

    // Both sides must negotiate DFLAG_ALIAS for the codec to accept op 33.
    let flags = DFlags::default();
    assert!(
        flags.contains(DFlag::Alias),
        "DFlags::default() must include DFLAG_ALIAS for this test"
    );

    let mut sender = Connection::establish(flags, 1, 1);
    let mut receiver = Connection::establish(flags, 1, 1);

    let node = Atom::from_utf8(b"dream@host").unwrap();
    let from_pid = Pid::new(node.clone(), 1, 0, 1);
    let alias_ref = Ref::new(node.clone(), 1, &[42, 7, 3]).expect("valid ref");
    let payload = erly_etf::Term::Atom(Atom::from_utf8(b"hello").unwrap());

    let wire = sender
        .send(DistMessage::AliasSend {
            from: from_pid.clone(),
            alias: alias_ref.clone(),
            message: payload.clone(),
            trace_token: None,
        })
        .expect("AliasSend encode must succeed");

    // Feed the wire bytes to the receiver.
    let events = receiver.feed_bytes(&wire);
    let messages: Vec<DistMessage> = events
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::Message(m) => Some(*m),
            _ => None,
        })
        .collect();

    assert_eq!(
        messages.len(),
        1,
        "exactly one DistMessage::AliasSend expected"
    );
    match &messages[0] {
        DistMessage::AliasSend {
            from,
            alias,
            message,
            trace_token,
        } => {
            assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
            assert_eq!(
                alias.ids(),
                alias_ref.ids(),
                "alias ref ids must survive codec"
            );
            assert_eq!(trace_token, &None, "no trace token in op-33 variant");
            match message {
                erly_etf::Term::Atom(a) => {
                    assert_eq!(a.as_str(), "hello", "payload atom must survive codec")
                }
                other => panic!("expected Atom payload; got {other:?}"),
            }
        }
        other => panic!("expected DistMessage::AliasSend; got {other:?}"),
    }
}

/// `choose_exit2_signal` (the `send_exit2` decision seam) picks the
/// `DOP_PAYLOAD_EXIT2` variant (op 26) when the peer negotiated
/// `DFLAG_EXIT_PAYLOAD` and the legacy `DOP_EXIT2` (op 8) otherwise.
/// `dreamvm` advertises `DFLAG_EXIT_PAYLOAD` and the sender selects the
/// variant from the negotiated flag, mirroring OTP's `erts_dsig_send_exit2`.
#[test]
fn exit2_signal_selection_matches_otp() {
    let from = ErlPid::new("dream@host".parse().unwrap(), 1, 0, 1);
    let to = ErlPid::new("otp@host".parse().unwrap(), 2, 0, 1);
    let reason = EtfTerm::Atom(Atom::from_utf8(b"kill").unwrap());

    assert!(matches!(
        choose_exit2_signal(true, from.clone(), to.clone(), reason.clone(), None),
        DistMessage::PayloadExit2 { .. }
    ));
    assert!(matches!(
        choose_exit2_signal(false, from, to, reason, None),
        DistMessage::Exit2 { .. }
    ));
}

/// The EEP-76 priority alias send `PeerConnection::send_alias` emits for the
/// `Altact` case crosses the wire as `DOP_ALTACT_SIG_SEND` (op 37) with
/// `FLG_ALIAS | FLG_PRIO` (0x05) and decodes back with `prio` set -- the
/// receiver then delivers it as a priority message. Proves erly's
/// codec (reused unchanged) carries the flag verbatim.
#[test]
fn priority_alias_send_sets_wire_prio_flag() {
    use erly_erldist::{AltactTarget, Connection, DFlags, DistEvent, DistMessage};
    use erly_symbols::{Atom, Pid, Ref};

    let flags = DFlags::default();
    assert!(
        flags.contains(DFlag::AltactSig),
        "DFlags::default() must negotiate DFLAG_ALTACT_SIG for op 37"
    );

    let mut sender = Connection::establish(flags, 1, 1);
    let mut receiver = Connection::establish(flags, 1, 1);

    let node = Atom::from_utf8(b"dream@host").unwrap();
    let from_pid = Pid::new(node.clone(), 1, 0, 1);
    let alias_ref = Ref::new(node.clone(), 1, &[42, 7, 3]).expect("valid ref");
    let payload = erly_etf::Term::Atom(Atom::from_utf8(b"urgent").unwrap());

    let wire = sender
        .send(DistMessage::AltactSigSend {
            from: from_pid.clone(),
            to: AltactTarget::Alias(alias_ref.clone()),
            is_exit: false,
            prio: true,
            payload: payload.clone(),
            trace_token: None,
        })
        .expect("AltactSigSend encode must succeed");

    let messages: Vec<DistMessage> = receiver
        .feed_bytes(&wire)
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::Message(m) => Some(*m),
            _ => None,
        })
        .collect();

    assert_eq!(messages.len(), 1, "exactly one AltactSigSend expected");
    match &messages[0] {
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            prio,
            ..
        } => {
            assert!(*prio, "the PRIO wire flag (0x01) must survive the codec");
            assert!(!*is_exit, "a priority alias SEND is not an exit signal");
            assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
            match to {
                AltactTarget::Alias(r) => {
                    assert_eq!(r.ids(), alias_ref.ids(), "alias ref ids must survive")
                }
                other => panic!("expected AltactTarget::Alias; got {other:?}"),
            }
        }
        other => panic!("expected DistMessage::AltactSigSend; got {other:?}"),
    }
}

#[tokio::test]
async fn inbound_pid_monitor_reservation_refusal_retries_without_publication() {
    let (mut peer, server_connection) = connected_test_peer().await;
    let atom_table = Arc::new(AtomTable::default());
    let domain = distributed_identity("client@127.0.0.1", 1);
    let target = domain.mint_pid(51, 0).expect("local monitored pid");
    let watcher = ErlPid::new("server@127.0.0.1".parse().unwrap(), 52, 0, 2);
    let reference = ErlRef::new("server@127.0.0.1".parse().unwrap(), 1, &[53]).unwrap();
    let (inbox, receiver) = DistInbox::new_in_domain(domain.clone());
    peer.bind_inbound_domain(&domain).unwrap();

    let monitor = DistEvent::Message(Box::new(DistMessage::MonitorP {
        from: watcher.clone(),
        to: MonitorTarget::Pid(target.to_erly()),
        ref_: reference.clone(),
    }));
    super::INBOUND_PRECOMMIT_RESERVATION_REFUSAL.with(|fault| fault.set(true));
    let failure = peer
        .route_events_to_inbox(vec![monitor], &inbox, &atom_table)
        .await
        .err()
        .expect("prepared monitor admission can be refused before publication");
    assert!(matches!(failure.error, DistError::InboundStorageCapacity));
    assert!(failure.unadmitted_events.is_empty());
    assert!(
        receiver.drain().is_empty(),
        "the refused monitor was not published"
    );
    assert!(
        peer.dist_monitors.is_empty(),
        "the refused monitor was not committed"
    );
    assert!(
        peer.retained_head.is_some(),
        "the exact inbound frame is retained"
    );
    assert!(peer.retained_projection.as_ref().unwrap().event.is_some());

    let retried = peer
        .route_events_to_inbox(Vec::new(), &inbox, &atom_table)
        .await
        .expect("retry the retained monitor after admission capacity returns");
    assert_eq!(retried.routed, 1);
    assert!(retried.closed.is_none());
    assert!(matches!(
        receiver.drain().as_slice(),
        [DreamDistEvent::MonitorP { to, ref_, by, .. }]
            if to == &target
                && ref_.to_erly() == reference
                && by.to_erly() == watcher
    ));
    assert!(peer.dist_monitors.contains(&reference));
    assert_eq!(peer.dist_monitors.len(), 1);

    drop(peer);
    drop(server_connection);
}

/// EEP-76 `exit(RemotePriorityAlias, R, [priority])`: the frame
/// `PeerConnection::send_exit2_alias` emits for a `[priority]` remote
/// alias-exit is `DOP_ALTACT_SIG_SEND` (op 37) with
/// `FLG_EXIT | FLG_ALIAS | FLG_PRIO` and survives the codec with both
/// `is_exit` and `prio` set. The owning node downgrades the prio bit if the
/// alias is not an active priority alias.
#[test]
fn priority_alias_exit_sets_wire_prio_and_exit_flags() {
    use erly_erldist::{AltactTarget, Connection, DFlags, DistEvent, DistMessage};
    use erly_symbols::{Atom, Pid, Ref};

    let flags = DFlags::default();
    assert!(
        flags.contains(DFlag::AltactSig),
        "DFlags::default() must negotiate DFLAG_ALTACT_SIG for op 37"
    );

    let mut sender = Connection::establish(flags, 1, 1);
    let mut receiver = Connection::establish(flags, 1, 1);

    let node = Atom::from_utf8(b"dream@host").unwrap();
    let from_pid = Pid::new(node.clone(), 1, 0, 1);
    let alias_ref = Ref::new(node.clone(), 1, &[9, 8, 7]).expect("valid ref");
    // Exactly the frame `send_exit2_alias(.., priority = true)` builds.
    let payload = erly_etf::Term::Atom(Atom::from_utf8(b"shutdown").unwrap());

    let wire = sender
        .send(DistMessage::AltactSigSend {
            from: from_pid.clone(),
            to: AltactTarget::Alias(alias_ref.clone()),
            is_exit: true,
            prio: true,
            payload: payload.clone(),
            trace_token: None,
        })
        .expect("AltactSigSend exit encode must succeed");

    let messages: Vec<DistMessage> = receiver
        .feed_bytes(&wire)
        .into_iter()
        .filter_map(|e| match e {
            DistEvent::Message(m) => Some(*m),
            _ => None,
        })
        .collect();

    assert_eq!(messages.len(), 1, "exactly one AltactSigSend exit expected");
    match &messages[0] {
        DistMessage::AltactSigSend {
            from,
            to,
            is_exit,
            prio,
            ..
        } => {
            assert!(*is_exit, "the EXIT wire flag must survive the codec");
            assert!(*prio, "the PRIO wire flag must survive the codec");
            assert_eq!(from.id(), from_pid.id(), "from pid id must survive codec");
            match to {
                AltactTarget::Alias(r) => {
                    assert_eq!(r.ids(), alias_ref.ids(), "alias ref ids must survive")
                }
                other => panic!("expected AltactTarget::Alias; got {other:?}"),
            }
        }
        other => panic!("expected DistMessage::AltactSigSend; got {other:?}"),
    }
}
