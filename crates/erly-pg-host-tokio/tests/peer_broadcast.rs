//! Unit tests for `PgHost`'s cross-node peer-broadcast state machine.
//!
//! These exercise the discover / local_data / update protocol over a single
//! local `Node` by feeding inbound protocol terms through
//! `handle_peer_message` and `handle_mailbox_event` and asserting the
//! resulting remote-membership view, plus the version-negotiated outbound
//! wire shapes via the pure `protocol` codec.
//!
//! The differential oracle that pins these shapes against real OTP lives in
//! `tests/oracle.rs`; these tests cover the state-machine transitions that
//! the oracle's curated sequence does not enumerate (unknown-peer update
//! drop, multi-peer merge, peer-disconnect removal driven by a node monitor).
//!
//! Remote pids are fabricated with `Pid::new` on a foreign node name; no
//! second node is started, so the protocol logic is tested in isolation from
//! the dist transport.

use std::net::SocketAddr;

use erly_etf::Term;
use erly_node_tokio::{MailboxEvent, MailboxOverflowPolicy, Node, NodeConfig, NodeMode};
use erly_pg_host_tokio::{GroupDelta, PeerMessage, PeerVersion, PgHost, decode_peer_message};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    Atom::from_utf8(s.as_bytes()).expect("valid atom")
}

fn scope() -> Atom {
    atom("test_scope")
}

fn group(s: &str) -> Term {
    Term::Atom(atom(s))
}

fn test_node_config() -> NodeConfig {
    NodeConfig {
        name: NodeName::parse("pg_peer_test@127.0.0.1").expect("valid node name"),
        cookie: "test_cookie".to_string(),
        mode: NodeMode::Hidden,
        bind: "127.0.0.1:0".parse::<SocketAddr>().expect("valid addr"),
        creation: 1,
        epmd_address: "127.0.0.1:4369".parse::<SocketAddr>().expect("valid addr"),
        spawn_handler: None,
        mailbox_overflow_default: MailboxOverflowPolicy::Unbounded,
        net_ticktime: std::time::Duration::from_secs(60),
    }
}

fn test_node() -> Node {
    Node::new(test_node_config()).expect("node builds")
}

/// A fabricated peer scope pid on a foreign node.
fn peer_pid(node: &str, id: u32) -> Pid {
    Pid::new(atom(node), id, 0, 1)
}

/// A fabricated remote member pid living on the same node as `peer`.
fn remote_member(node: &str, id: u32) -> Pid {
    Pid::new(atom(node), id, 0, 1)
}

fn members_sorted(mut pids: Vec<Pid>) -> Vec<Pid> {
    pids.sort();
    pids
}

// ---------------------------------------------------------------------------
// Codec round-trips and version negotiation
// ---------------------------------------------------------------------------

#[test]
fn discover_decodes_with_version() {
    let self_pid = peer_pid("a@h", 1);
    let term = Term::Tuple(vec![
        Term::Atom(atom("discover")),
        Term::Pid(self_pid.clone()),
        Term::SmallInteger(1),
    ]);
    match decode_peer_message(&term) {
        Some(PeerMessage::Discover { peer, version }) => {
            assert_eq!(peer, self_pid);
            assert_eq!(version, PeerVersion::V1);
        }
        other => panic!("expected Discover, got {other:?}"),
    }
    // A v0 peer's discover carries version 0.
    let v0 = Term::Tuple(vec![
        Term::Atom(atom("discover")),
        Term::Pid(self_pid),
        Term::SmallInteger(0),
    ]);
    match decode_peer_message(&v0) {
        Some(PeerMessage::Discover { version, .. }) => assert_eq!(version, PeerVersion::V0),
        other => panic!("expected Discover, got {other:?}"),
    }
}

#[test]
fn legacy_sync_decodes_as_v0_local_data() {
    // {sync, Peer, [{g, [Pid]}]}
    let peer = peer_pid("b@h", 2);
    let m = remote_member("b@h", 3);
    let term = Term::Tuple(vec![
        Term::Atom(atom("sync")),
        Term::Pid(peer.clone()),
        Term::List {
            elements: vec![Term::Tuple(vec![
                group("g"),
                Term::List {
                    elements: vec![Term::Pid(m.clone())],
                    tail: Box::new(Term::Nil),
                },
            ])],
            tail: Box::new(Term::Nil),
        },
    ]);
    match decode_peer_message(&term) {
        Some(PeerMessage::LocalData {
            peer: p,
            version,
            local,
        }) => {
            assert_eq!(p, peer);
            assert_eq!(version, PeerVersion::V0);
            assert_eq!(local, vec![(group("g"), vec![m])]);
        }
        other => panic!("expected LocalData, got {other:?}"),
    }
}

#[test]
fn legacy_join_and_leave_decode_as_update() {
    let peer = peer_pid("c@h", 4);
    let m = remote_member("c@h", 5);
    // {join, Peer, g, Pid}  (single pid widens to a one-element list)
    let join = Term::Tuple(vec![
        Term::Atom(atom("join")),
        Term::Pid(peer.clone()),
        group("g"),
        Term::Pid(m.clone()),
    ]);
    match decode_peer_message(&join) {
        Some(PeerMessage::Update { peer: p, deltas }) => {
            assert_eq!(p, peer);
            assert_eq!(
                deltas,
                vec![GroupDelta {
                    group: group("g"),
                    add: vec![m.clone()],
                    remove: vec![],
                }]
            );
        }
        other => panic!("expected Update, got {other:?}"),
    }
    // {leave, Peer, Pid, [g]}
    let leave = Term::Tuple(vec![
        Term::Atom(atom("leave")),
        Term::Pid(peer.clone()),
        Term::Pid(m.clone()),
        Term::List {
            elements: vec![group("g")],
            tail: Box::new(Term::Nil),
        },
    ]);
    match decode_peer_message(&leave) {
        Some(PeerMessage::Update { deltas, .. }) => {
            assert_eq!(
                deltas,
                vec![GroupDelta {
                    group: group("g"),
                    add: vec![],
                    remove: vec![m],
                }]
            );
        }
        other => panic!("expected Update, got {other:?}"),
    }
}

#[test]
fn non_protocol_term_decodes_to_none() {
    assert!(decode_peer_message(&Term::Atom(atom("hello"))).is_none());
    assert!(decode_peer_message(&Term::Tuple(vec![Term::Atom(atom("noise"))])).is_none());
}

// ---------------------------------------------------------------------------
// State machine: discover / local_data / update
// ---------------------------------------------------------------------------

#[tokio::test]
async fn local_data_populates_remote_view() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;

    let peer = peer_pid("peer@h", 100);
    let m1 = remote_member("peer@h", 101);
    let m2 = remote_member("peer@h", 102);

    // Peer announces itself, then sends its full local snapshot.
    let discover = Term::Tuple(vec![
        Term::Atom(atom("discover")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
    ]);
    pg.handle_peer_message(&discover, &node).await.unwrap();

    let local_data = Term::Tuple(vec![
        Term::Atom(atom("local_data")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
        Term::Map(vec![(
            group("g"),
            Term::List {
                elements: vec![Term::Pid(m1.clone()), Term::Pid(m2.clone())],
                tail: Box::new(Term::Nil),
            },
        )]),
    ]);
    pg.handle_peer_message(&local_data, &node).await.unwrap();

    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1, m2])
    );
    // which_groups must include a remote-only group (OTP's global view),
    // matching the overlay get_members merges -- regression guard for the
    // local-only which_groups divergence.
    assert_eq!(pg.which_groups(), vec![group("g")]);
    // Local view is untouched by remote membership.
    assert!(pg.get_local_members(&group("g")).is_empty());
    assert_eq!(pg.peers().len(), 1);
}

#[tokio::test]
async fn update_applies_incremental_delta() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;
    let peer = peer_pid("peer@h", 200);
    let m1 = remote_member("peer@h", 201);
    let m2 = remote_member("peer@h", 202);

    // Establish the peer via discover + empty snapshot.
    pg.handle_peer_message(
        &Term::Tuple(vec![
            Term::Atom(atom("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
        ]),
        &node,
    )
    .await
    .unwrap();

    // Peer joins m1, m2 then leaves m1.
    let join = Term::Tuple(vec![
        Term::Atom(atom("update")),
        Term::Pid(peer.clone()),
        Term::List {
            elements: vec![Term::Tuple(vec![
                group("g"),
                Term::List {
                    elements: vec![Term::Pid(m1.clone()), Term::Pid(m2.clone())],
                    tail: Box::new(Term::Nil),
                },
                Term::Nil,
            ])],
            tail: Box::new(Term::Nil),
        },
    ]);
    pg.handle_peer_message(&join, &node).await.unwrap();
    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1.clone(), m2.clone()])
    );

    let leave = Term::Tuple(vec![
        Term::Atom(atom("update")),
        Term::Pid(peer.clone()),
        Term::List {
            elements: vec![Term::Tuple(vec![
                group("g"),
                Term::Nil,
                Term::List {
                    elements: vec![Term::Pid(m1)],
                    tail: Box::new(Term::Nil),
                },
            ])],
            tail: Box::new(Term::Nil),
        },
    ]);
    pg.handle_peer_message(&leave, &node).await.unwrap();
    assert_eq!(pg.get_members(&group("g")), vec![m2]);
}

#[tokio::test]
async fn update_from_unknown_peer_is_dropped() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;
    let stranger = peer_pid("stranger@h", 300);
    let m = remote_member("stranger@h", 301);

    // No prior discover: this peer is unknown. OTP drops it (race guard).
    let handled = pg
        .handle_peer_message(
            &Term::Tuple(vec![
                Term::Atom(atom("update")),
                Term::Pid(stranger),
                Term::List {
                    elements: vec![Term::Tuple(vec![
                        group("g"),
                        Term::List {
                            elements: vec![Term::Pid(m)],
                            tail: Box::new(Term::Nil),
                        },
                        Term::Nil,
                    ])],
                    tail: Box::new(Term::Nil),
                },
            ]),
            &node,
        )
        .await
        .unwrap();
    // It is a recognised protocol message (handled=true) but applied nothing.
    assert!(handled);
    assert!(pg.get_members(&group("g")).is_empty());
}

#[tokio::test]
async fn two_peers_merge_into_overlay_view() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;
    let p1 = peer_pid("n1@h", 400);
    let p2 = peer_pid("n2@h", 500);
    let m1 = remote_member("n1@h", 401);
    let m2 = remote_member("n2@h", 501);

    for (peer, member) in [(&p1, &m1), (&p2, &m2)] {
        pg.handle_peer_message(
            &Term::Tuple(vec![
                Term::Atom(atom("discover")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
            ]),
            &node,
        )
        .await
        .unwrap();
        pg.handle_peer_message(
            &Term::Tuple(vec![
                Term::Atom(atom("local_data")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
                Term::Map(vec![(
                    group("g"),
                    Term::List {
                        elements: vec![Term::Pid(member.clone())],
                        tail: Box::new(Term::Nil),
                    },
                )]),
            ]),
            &node,
        )
        .await
        .unwrap();
    }

    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1, m2])
    );
    assert_eq!(pg.peers().len(), 2);
}

#[tokio::test]
async fn peer_disconnect_removes_its_members_only() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;
    let p1 = peer_pid("n1@h", 600);
    let p2 = peer_pid("n2@h", 700);
    let m1 = remote_member("n1@h", 601);
    let m2 = remote_member("n2@h", 701);

    for (peer, member) in [(&p1, &m1), (&p2, &m2)] {
        pg.handle_peer_message(
            &Term::Tuple(vec![
                Term::Atom(atom("discover")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
            ]),
            &node,
        )
        .await
        .unwrap();
        pg.handle_peer_message(
            &Term::Tuple(vec![
                Term::Atom(atom("local_data")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
                Term::Map(vec![(
                    group("g"),
                    Term::List {
                        elements: vec![Term::Pid(member.clone())],
                        tail: Box::new(Term::Nil),
                    },
                )]),
            ]),
            &node,
        )
        .await
        .unwrap();
    }

    // n1 disconnects; only its member is removed.
    pg.handle_peer_disconnected(&node, &NodeName::parse("n1@h").unwrap())
        .await;
    assert_eq!(pg.get_members(&group("g")), vec![m2]);
    assert_eq!(pg.peers().len(), 1);
}

#[tokio::test]
async fn mailbox_message_routes_through_state_machine() {
    let node = test_node();
    let mut pg = PgHost::with_node(&node, scope()).await;
    let peer = peer_pid("peer@h", 800);
    let m = remote_member("peer@h", 801);

    // Deliver discover + local_data as MailboxEvent::Message, exactly as the
    // node delivers an inbound REG_SEND to the host's mailbox.
    pg.handle_mailbox_event(
        MailboxEvent::Message(Term::Tuple(vec![
            Term::Atom(atom("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
        ])),
        &node,
    )
    .await
    .unwrap();
    pg.handle_mailbox_event(
        MailboxEvent::Message(Term::Tuple(vec![
            Term::Atom(atom("local_data")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
            Term::Map(vec![(
                group("g"),
                Term::List {
                    elements: vec![Term::Pid(m.clone())],
                    tail: Box::new(Term::Nil),
                },
            )]),
        ])),
        &node,
    )
    .await
    .unwrap();

    assert_eq!(pg.get_members(&group("g")), vec![m]);
}
