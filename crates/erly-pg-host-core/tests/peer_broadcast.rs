//! Unit tests for `PgHost`'s cross-node peer-broadcast state machine.
//!
//! These exercise the discover / local_data / update protocol over a
//! `StubSubstrate` by feeding inbound protocol terms through
//! `handle_peer_message` and `handle_event`, then asserting the resulting
//! remote-membership view.
//!
//! Also covers the codec round-trip tests for the pure protocol codec, ported
//! from `erly-pg-host-tokio/tests/peer_broadcast.rs`. All tests are plain
//! sync (no async, no tokio dep).
//!
//! Coverage:
//! - Codec: `decode_peer_message` decodes discover (v0, v1), legacy sync,
//!   legacy join/leave, bare local_data passthrough, non-protocol term.
//! - State machine: local_data populates remote view; update applies
//!   incremental delta; update from unknown peer is dropped; two-peer merge;
//!   peer-disconnect removes only its members (via `NodeDown`); `which_groups`
//!   includes a remote-only group; `peers()` count.
//! - `handle_event` with `SubstrateEvent::Message` routes to the state machine.
//! - `enable_peer_broadcast` with initial peers sends discover.
//! - `NodeUp` auto-discover when enabled.

use erly_etf::Term;
use erly_node_substrate::SubstrateEvent;
use erly_node_substrate_conformance::StubSubstrate;
use erly_pg_host_core::{GroupDelta, PeerMessage, PeerVersion, PgHost, decode_peer_message};
use erly_symbols::{Atom, NodeName, Pid};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn scope() -> Atom {
    Atom::known("test_scope")
}

fn group(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn stub() -> StubSubstrate {
    StubSubstrate::new("local@h")
}

/// A fabricated peer scope pid on a foreign node.
fn peer_pid(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
}

/// A fabricated remote member pid.
fn remote_member(node: &str, id: u32) -> Pid {
    Pid::new(Atom::known(node), id, 0, 1)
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
        Term::Atom(Atom::known("discover")),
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
        Term::Atom(Atom::known("discover")),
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
        Term::Atom(Atom::known("sync")),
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
        Term::Atom(Atom::known("join")),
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
        Term::Atom(Atom::known("leave")),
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
    assert!(decode_peer_message(&Term::Atom(Atom::known("hello"))).is_none());
    assert!(decode_peer_message(&Term::Tuple(vec![Term::Atom(Atom::known("noise"))])).is_none());
}

// ---------------------------------------------------------------------------
// State machine: discover / local_data / update
// ---------------------------------------------------------------------------

#[test]
fn local_data_populates_remote_view() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    let peer = peer_pid("peer@h", 100);
    let m1 = remote_member("peer@h", 101);
    let m2 = remote_member("peer@h", 102);

    // Peer announces itself, then sends its full local snapshot.
    let discover = Term::Tuple(vec![
        Term::Atom(Atom::known("discover")),
        Term::Pid(peer.clone()),
        Term::SmallInteger(1),
    ]);
    pg.handle_peer_message(&mut sub, &discover).unwrap();

    let local_data = Term::Tuple(vec![
        Term::Atom(Atom::known("local_data")),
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
    pg.handle_peer_message(&mut sub, &local_data).unwrap();

    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1, m2])
    );
    // which_groups must include a remote-only group (OTP's global view).
    assert_eq!(pg.which_groups(), vec![group("g")]);
    // Local view is untouched by remote membership.
    assert!(pg.get_local_members(&group("g")).is_empty());
    assert_eq!(pg.peers().len(), 1);
}

#[test]
fn update_applies_incremental_delta() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let peer = peer_pid("peer@h", 200);
    let m1 = remote_member("peer@h", 201);
    let m2 = remote_member("peer@h", 202);

    // Establish the peer via discover + empty snapshot.
    pg.handle_peer_message(
        &mut sub,
        &Term::Tuple(vec![
            Term::Atom(Atom::known("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
        ]),
    )
    .unwrap();

    // Peer joins m1, m2 then leaves m1.
    let join = Term::Tuple(vec![
        Term::Atom(Atom::known("update")),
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
    pg.handle_peer_message(&mut sub, &join).unwrap();
    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1.clone(), m2.clone()])
    );

    let leave = Term::Tuple(vec![
        Term::Atom(Atom::known("update")),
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
    pg.handle_peer_message(&mut sub, &leave).unwrap();
    assert_eq!(pg.get_members(&group("g")), vec![m2]);
}

#[test]
fn update_from_unknown_peer_is_dropped() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let stranger = peer_pid("stranger@h", 300);
    let m = remote_member("stranger@h", 301);

    // No prior discover: this peer is unknown. OTP drops it (race guard).
    let handled = pg
        .handle_peer_message(
            &mut sub,
            &Term::Tuple(vec![
                Term::Atom(Atom::known("update")),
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
        )
        .unwrap();
    // It is a recognised protocol message (handled=true) but applied nothing.
    assert!(handled);
    assert!(pg.get_members(&group("g")).is_empty());
}

#[test]
fn two_peers_merge_into_overlay_view() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let p1 = peer_pid("n1@h", 400);
    let p2 = peer_pid("n2@h", 500);
    let m1 = remote_member("n1@h", 401);
    let m2 = remote_member("n2@h", 501);

    for (peer, member) in [(&p1, &m1), (&p2, &m2)] {
        pg.handle_peer_message(
            &mut sub,
            &Term::Tuple(vec![
                Term::Atom(Atom::known("discover")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
            ]),
        )
        .unwrap();
        pg.handle_peer_message(
            &mut sub,
            &Term::Tuple(vec![
                Term::Atom(Atom::known("local_data")),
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
        )
        .unwrap();
    }

    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1, m2])
    );
    assert_eq!(pg.peers().len(), 2);
}

#[test]
fn peer_disconnect_removes_its_members_only_via_nodedown() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let p1 = peer_pid("n1@h", 600);
    let p2 = peer_pid("n2@h", 700);
    let m1 = remote_member("n1@h", 601);
    let m2 = remote_member("n2@h", 701);

    for (peer, member) in [(&p1, &m1), (&p2, &m2)] {
        pg.handle_peer_message(
            &mut sub,
            &Term::Tuple(vec![
                Term::Atom(Atom::known("discover")),
                Term::Pid(peer.clone()),
                Term::SmallInteger(1),
            ]),
        )
        .unwrap();
        pg.handle_peer_message(
            &mut sub,
            &Term::Tuple(vec![
                Term::Atom(Atom::known("local_data")),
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
        )
        .unwrap();
    }

    // n1 disconnects via NodeDown -- only its member is removed.
    pg.handle_event(
        &mut sub,
        SubstrateEvent::NodeDown {
            node: NodeName::parse("n1@h").unwrap(),
            reason: Term::Atom(Atom::known("connection_closed")),
        },
    )
    .unwrap();

    assert_eq!(pg.get_members(&group("g")), vec![m2]);
    assert_eq!(pg.peers().len(), 1);
}

#[test]
fn which_groups_includes_remote_only_group() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let peer = peer_pid("peer@h", 800);
    let m = remote_member("peer@h", 801);

    pg.handle_peer_message(
        &mut sub,
        &Term::Tuple(vec![
            Term::Atom(Atom::known("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
        ]),
    )
    .unwrap();
    pg.handle_peer_message(
        &mut sub,
        &Term::Tuple(vec![
            Term::Atom(Atom::known("local_data")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
            Term::Map(vec![(
                group("remote_only"),
                Term::List {
                    elements: vec![Term::Pid(m)],
                    tail: Box::new(Term::Nil),
                },
            )]),
        ]),
    )
    .unwrap();

    // which_groups must include the remote-only group.
    assert!(
        pg.which_groups().contains(&group("remote_only")),
        "which_groups must include remote-only groups"
    );
    // Local view must be untouched.
    assert!(pg.get_local_members(&group("remote_only")).is_empty());
}

#[test]
fn handle_event_message_routes_through_state_machine() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let peer = peer_pid("peer@h", 900);
    let m = remote_member("peer@h", 901);

    // Deliver discover + local_data via SubstrateEvent::Message, exactly as
    // the substrate delivers an inbound REG_SEND to the host's event handler.
    pg.handle_event(
        &mut sub,
        SubstrateEvent::Message(Term::Tuple(vec![
            Term::Atom(Atom::known("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(1),
        ])),
    )
    .unwrap();
    pg.handle_event(
        &mut sub,
        SubstrateEvent::Message(Term::Tuple(vec![
            Term::Atom(Atom::known("local_data")),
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
    )
    .unwrap();

    assert_eq!(pg.get_members(&group("g")), vec![m]);
}

#[test]
fn enable_peer_broadcast_sends_discover_to_initial_peers() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    let initial_peer = NodeName::parse("peer@h").unwrap();
    pg.enable_peer_broadcast(&mut sub, &[initial_peer]).unwrap();

    // The stub should have recorded a send to the scope name on the peer node.
    let ops = sub.ops();
    let discover_sent = ops.iter().any(|op| {
        use erly_node_substrate_conformance::StubSubstrateOp;
        if let StubSubstrateOp::Send { target, .. } = op {
            target.contains("test_scope") && target.contains("peer@h")
        } else {
            false
        }
    });
    assert!(discover_sent, "expected discover sent to initial peer");
}

#[test]
fn nodeup_event_sends_discover_when_enabled() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    // Enable peer broadcast (no initial peers).
    pg.enable_peer_broadcast(&mut sub, &[]).unwrap();

    let new_peer = NodeName::parse("newnode@h").unwrap();
    pg.handle_event(&mut sub, SubstrateEvent::NodeUp(new_peer))
        .unwrap();

    let ops = sub.ops();
    let discover_sent = ops.iter().any(|op| {
        use erly_node_substrate_conformance::StubSubstrateOp;
        if let StubSubstrateOp::Send { target, .. } = op {
            target.contains("test_scope") && target.contains("newnode@h")
        } else {
            false
        }
    });
    assert!(
        discover_sent,
        "NodeUp should trigger discover when broadcast is enabled"
    );
}

#[test]
fn nodeup_event_ignored_when_not_enabled() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    // Do NOT call enable_peer_broadcast.
    let new_peer = NodeName::parse("newnode@h").unwrap();
    pg.handle_event(&mut sub, SubstrateEvent::NodeUp(new_peer))
        .unwrap();

    // No sends should have happened (the host's own spawn does not count
    // as a Send op in the stub).
    let ops = sub.ops();
    let has_send = ops.iter().any(|op| {
        use erly_node_substrate_conformance::StubSubstrateOp;
        matches!(op, StubSubstrateOp::Send { .. })
    });
    assert!(
        !has_send,
        "NodeUp before enable_peer_broadcast must not trigger discover"
    );
}
