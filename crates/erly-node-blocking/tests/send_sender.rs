//! Outbound `DOP_SEND_SENDER` selection for `erly-node-blocking`.
//!
//! When a peer negotiates `DFLAG_SEND_SENDER`, an outbound message send to a
//! remote pid must go out as `DistMessage::SendSender` (`DOP_SEND_SENDER`,
//! op 22) carrying the sender pid, instead of the legacy `DistMessage::Send`
//! (`DOP_SEND`, whose sender slot is the empty-atom cookie). This mirrors OTP
//! `erts_dsig_send_msg` (dist.c:1683-1691): the flag flips `sender_id` from
//! `am_Empty` to the real `sender->common.id`.
//!
//! These tests live in a separate file (not `unit.rs`) so they never collide
//! with concurrent edits there. The `connect_peer_with_dflags` harness is
//! re-created locally because integration-test helpers are not shared across
//! test binaries.
//!
//! Coverage:
//! - remote-pid send to a peer WITH `DFlag::SendSender` -> `SendSender` (op 22)
//!   carrying the node's own synthetic pid as `from`.
//! - remote-pid send to a peer WITHOUT the flag -> legacy `Send`.

use std::time::Duration;

use erly_erldist::DistMessage;
use erly_erldist_blocking::connect_at;
use erly_erldist_blocking::{ConnectOptions, DFlag, DFlags, HandshakeIdentity, HandshakeRole};
use erly_etf::Term;
use erly_node_blocking::{
    GlobalStrategy, MailboxOverflowPolicy, NetKernelStrategy, Node, NodeConfig, NodeEvent,
    NodeMode, SendTarget,
};
use erly_symbols::{Atom, NodeName, Pid};

fn node_name(s: &str) -> NodeName {
    NodeName::parse(s).expect("valid node name in test")
}

fn make_config_named(name: &str, creation: u32, cookie: &str) -> NodeConfig {
    NodeConfig {
        name: node_name(name),
        cookie: cookie.to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse().unwrap(),
        creation,
        epmd: erly_epmd::blocking::ConnectOptions::default(),
        global_strategy: GlobalStrategy::HonestStub,
        net_kernel_strategy: NetKernelStrategy::Minimal,
        system_message_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: Duration::from_secs(60),
        tls: None,
        tls_connect: None,
        spawn_defer_timeout: None,
    }
}

fn make_pid_for_peer(peer_name: &str, id: u32) -> Pid {
    Pid::new(Atom::from_utf8(peer_name.as_bytes()).unwrap(), id, 0, 3)
}

/// The node's own synthetic pid (`peek_or_synthetic_pid`): id=0, serial=0,
/// carrying the node atom and creation. This is the `from` an outbound
/// `SendSender` must carry.
fn node_self_pid(node_name_str: &str, creation: u32) -> Pid {
    Pid::new(
        Atom::from_utf8(node_name_str.as_bytes()).unwrap(),
        0,
        0,
        creation,
    )
}

/// Connect a synthesized peer to `node` with the supplied dflags; returns the
/// accepted `DistConnection`.
fn connect_peer_with_dflags(
    node: &mut Node,
    peer_name: &str,
    node_name_str: &str,
    cookie: &str,
    dflags: DFlags,
) -> erly_node_blocking::DistConnection {
    let listen_addr = node.listen_addr();
    let peer_node = NodeName::parse(peer_name).unwrap();
    let acceptor_node = NodeName::parse(node_name_str).unwrap();
    let creation = 3u32;
    let cookie_str = cookie.to_string();

    let thread = std::thread::spawn(move || {
        let peer_identity =
            HandshakeIdentity::new(peer_node, creation, HandshakeRole::Initiator, dflags);
        connect_at(
            listen_addr,
            &peer_identity,
            &acceptor_node,
            &cookie_str,
            &ConnectOptions::default(),
        )
    });

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let events = node.poll(Duration::from_millis(10));
        if events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        {
            break;
        }
    }

    thread
        .join()
        .expect("initiator thread panicked")
        .expect("connect_at should succeed")
}

fn drain_peer_connected(node: &mut Node, peer_conn: &mut erly_node_blocking::DistConnection) {
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    while std::time::Instant::now() < deadline {
        let _ = peer_conn.poll(Duration::from_millis(5));
        let events = node.poll(Duration::from_millis(5));
        if events
            .iter()
            .any(|e| matches!(e, NodeEvent::PeerConnected { .. }))
        {
            break;
        }
    }
}

/// F-DFLAG-SENDSENDER-1: an outbound send to a peer that negotiated
/// `DFlag::SendSender` must produce `DistMessage::SendSender` (op 22) carrying
/// the node's own synthetic pid as `from`.
#[test]
fn remote_send_uses_send_sender_when_dflag_set() {
    let cookie = "sendsender_cookie";
    let node_name_str = "sendsender_node@127.0.0.1";
    let peer_name_str = "sendsender_peer@127.0.0.1";
    let creation = 1u32;

    let mut node =
        Node::start_no_epmd(make_config_named(node_name_str, creation, cookie)).expect("start");

    // Peer WITH SendSender (DFlags::default() already includes it).
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default().clear(DFlag::Published),
    );
    drain_peer_connected(&mut node, &mut peer_conn);

    let remote_pid = make_pid_for_peer(peer_name_str, 77);
    node.send(
        SendTarget::RemotePid(remote_pid.clone()),
        Term::Atom(Atom::known("hello")),
    )
    .expect("send");

    let expected_from = node_self_pid(node_name_str, creation);
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_send_sender = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::SendSender { from, to, .. } if to == remote_pid => {
                        assert_eq!(
                            from, expected_from,
                            "SendSender must carry the node's own synthetic pid as sender"
                        );
                        got_send_sender = true;
                    }
                    DistMessage::Send { to, .. } if to == remote_pid => {
                        panic!(
                            "expected SendSender (op 22) for SendSender peer; \
                             got legacy Send"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_send_sender {
            break;
        }
    }

    assert!(
        got_send_sender,
        "peer with DFlag::SendSender must receive DistMessage::SendSender (op 22)"
    );

    node.shutdown().unwrap();
}

/// F-DFLAG-SENDSENDER-2: an outbound send to a peer that did NOT negotiate
/// `DFlag::SendSender` must produce the legacy `DistMessage::Send`.
#[test]
fn remote_send_uses_legacy_send_when_dflag_unset() {
    let cookie = "legacysend_cookie";
    let node_name_str = "legacysend_node@127.0.0.1";
    let peer_name_str = "legacysend_peer@127.0.0.1";

    let mut node = Node::start_no_epmd(make_config_named(node_name_str, 1, cookie)).expect("start");

    // Peer WITHOUT SendSender.
    let mut peer_conn = connect_peer_with_dflags(
        &mut node,
        peer_name_str,
        node_name_str,
        cookie,
        DFlags::default()
            .clear(DFlag::Published)
            .clear(DFlag::SendSender),
    );
    drain_peer_connected(&mut node, &mut peer_conn);

    let remote_pid = make_pid_for_peer(peer_name_str, 77);
    node.send(
        SendTarget::RemotePid(remote_pid.clone()),
        Term::Atom(Atom::known("hello")),
    )
    .expect("send");

    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    let mut got_legacy_send = false;
    while std::time::Instant::now() < deadline {
        let _ = node.poll(Duration::from_millis(5));
        let events = peer_conn.poll(Duration::from_millis(5)).unwrap_or_default();
        for ev in events {
            if let erly_erldist::DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Send { to, .. } if to == remote_pid => {
                        got_legacy_send = true;
                    }
                    DistMessage::SendSender { to, .. } if to == remote_pid => {
                        panic!(
                            "expected legacy Send for non-SendSender peer; \
                             got SendSender (op 22)"
                        );
                    }
                    _ => {}
                }
            }
        }
        if got_legacy_send {
            break;
        }
    }

    assert!(
        got_legacy_send,
        "peer without DFlag::SendSender must receive legacy DistMessage::Send"
    );

    node.shutdown().unwrap();
}
