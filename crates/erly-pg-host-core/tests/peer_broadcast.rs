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
use erly_node_substrate::{NodeSubstrate, SpawnOptions, SubstrateEvent};
use erly_node_substrate_conformance::{StubSubstrate, StubSubstrateOp};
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
fn local_nodeup_event_is_ignored_when_enabled() {
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    pg.enable_peer_broadcast(&mut sub, &[]).unwrap();

    let local_node = NodeName::parse("local@h").unwrap();
    pg.handle_event(&mut sub, SubstrateEvent::NodeUp(local_node))
        .unwrap();

    let has_send = sub
        .ops()
        .iter()
        .any(|op| matches!(op, StubSubstrateOp::Send { .. }));
    assert!(
        !has_send,
        "NodeUp for the local node must not trigger discover"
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

// ---------------------------------------------------------------------------
// v0 peer-protocol state-machine paths (OTP 23-28 legacy)
//
// The v0 wire forms (`sync` / `join` / `leave`) live alongside v1
// (`local_data` / `update`) inside the state machine. Negotiated per peer
// from the version field in the inbound `discover`, the host must:
//   - reply to a v0 peer's discover with `{sync, Self, Proplist}`
//     (`pg.erl::translate_local_data` legacy clause), NOT the v1
//     `{local_data, Self, 0, Map}`,
//   - broadcast a join to a v0 peer as `{join, Self, Group, Pids}` and a
//     leave as `{leave, Self, Pids, [Groups]}` (`pg.erl::translate_update`
//     legacy clause), NOT a v1 `{update, ...}`,
//   - accept an inbound v0 `{sync, Peer, Proplist}` and register the
//     snapshot exactly as it would a v1 `local_data` (`pg.erl::translate_message`
//     legacy clause normalises both into the same downstream shape).
// ---------------------------------------------------------------------------

/// Peel `{'$gen_cast', Inner}` off `term`, returning `Inner` or `term` if
/// the envelope is absent. Mirrors the encoder's wrap of the discover reply
/// (`encode_local_data` wraps for both v0 and v1).
fn peel_gen_cast(term: &Term) -> &Term {
    if let Term::Tuple(elems) = term
        && elems.len() == 2
        && matches!(&elems[0], Term::Atom(a) if a.as_str() == "$gen_cast")
    {
        return &elems[1];
    }
    term
}

/// The tag atom at position 0 of an outer tuple, or `None` for non-tuples
/// / empty tuples / non-atom first element.
fn tuple_tag(term: &Term) -> Option<&str> {
    match term {
        Term::Tuple(elems) => match elems.first() {
            Some(Term::Atom(a)) => Some(a.as_str()),
            _ => None,
        },
        _ => None,
    }
}

#[test]
fn v0_peer_discover_triggers_sync_reply_not_local_data() {
    // OTP `pg.erl::translate_local_data` (legacy clause): a v1 node replying
    // to a v0 peer's discover returns `{'$plain_message', {sync, self(),
    // maps:to_list(LocalState)}}`, which `data_publisher` then sends. The v0
    // peer would not recognise the v1 `{local_data, Self, 0, Map}` shape, so
    // the state machine MUST emit the legacy 3-tuple.
    //
    // We feed a v0 discover and assert the recorded outbound reply is
    // `{'$gen_cast', {sync, Self, [{Group, [Pid]}]}}`, NOT the v1
    // `{local_data, Self, 0, #{Group => [Pid]}}`.
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let self_pid = pg.self_pid().clone();

    // Seed a local member so the snapshot is non-trivial. join_many requires a
    // local pid; spawn one and use it as the group member.
    let local_member = sub
        .spawn_local(SpawnOptions { trap_exit: false })
        .unwrap()
        .0;
    pg.join_many(&mut sub, group("g"), vec![local_member.clone()])
        .unwrap();

    let ops_before = sub.ops().len();

    // Inbound v0 discover: `{discover, Peer, 0}`.
    let peer = peer_pid("v0peer@h", 100);
    pg.handle_peer_message(
        &mut sub,
        &Term::Tuple(vec![
            Term::Atom(Atom::known("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(0),
        ]),
    )
    .unwrap();

    // Collect only the sends that came from this discover.
    let new_ops: Vec<_> = sub.ops().into_iter().skip(ops_before).collect();
    let new_payloads: Vec<Term> = new_ops
        .into_iter()
        .filter_map(|op| match op {
            StubSubstrateOp::Send { message, .. } => Some(message),
            _ => None,
        })
        .collect();

    // The first send is the discover reply (the second is our own discover
    // back to the new peer; see data_publisher.erl::handle_info({discover,...})
    // mutual-discovery).
    let reply = new_payloads
        .iter()
        .map(peel_gen_cast)
        .find(|t| matches!(tuple_tag(t), Some("sync") | Some("local_data")))
        .expect("expected discover reply (sync or local_data) in outbound sends");

    // Must be the legacy 3-tuple, NOT v1's 4-tuple.
    match reply {
        Term::Tuple(elems) => {
            assert_eq!(
                tuple_tag(reply),
                Some("sync"),
                "v0 peer must get sync reply, got tag {:?}: {reply:?}",
                tuple_tag(reply)
            );
            assert_eq!(elems.len(), 3, "{{sync, Self, Proplist}} is a 3-tuple");
            assert!(
                matches!(&elems[1], Term::Pid(p) if p == &self_pid),
                "sync carries Self pid"
            );
            // Proplist body: `[{Group, [Member]}]`.
            match &elems[2] {
                Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                    assert_eq!(elements.len(), 1, "one group in snapshot");
                    match &elements[0] {
                        Term::Tuple(t) if t.len() == 2 => {
                            assert_eq!(&t[0], &group("g"));
                            // `[Member]`
                            match &t[1] {
                                Term::List {
                                    elements: pids,
                                    tail: t2,
                                } if matches!(**t2, Term::Nil) => {
                                    assert_eq!(pids.len(), 1);
                                    assert!(matches!(&pids[0], Term::Pid(p) if p == &local_member));
                                }
                                other => panic!("expected pid list, got {other:?}"),
                            }
                        }
                        other => panic!("expected {{Group, Pids}} tuple, got {other:?}"),
                    }
                }
                other => panic!("expected proplist body, got {other:?}"),
            }
        }
        other => panic!("expected tuple, got {other:?}"),
    }

    // Guard against regression: no v1 `local_data` 4-tuple should appear.
    let v1_replies = new_payloads
        .iter()
        .map(peel_gen_cast)
        .filter(|t| matches!(tuple_tag(t), Some("local_data")))
        .count();
    assert_eq!(
        v1_replies, 0,
        "v0 peer must not receive v1 local_data shape"
    );
}

#[test]
fn v0_peer_broadcast_update_splits_into_legacy_join_and_leave() {
    // OTP `pg.erl::translate_update` (legacy clause): a v1 update bound for a
    // v0 peer is split into a list of `{leave, Self, Remove, Groups}` followed
    // by `{join, Self, Group, Add}` plain messages (leaves precede joins; one
    // leave per shared-remove-set, one join per group). Our `encode_update`
    // implements the same split.
    //
    // We establish a v0 peer (via v0 discover), then issue both a local join
    // and a local leave that share a single group. The recorded outbound
    // sends to that peer MUST be the legacy 4-tuples, NOT a single v1
    // `{update, Self, [...]}`.
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();
    let self_pid = pg.self_pid().clone();

    // Establish a v0 peer.
    let peer = peer_pid("v0peer@h", 200);
    pg.handle_peer_message(
        &mut sub,
        &Term::Tuple(vec![
            Term::Atom(Atom::known("discover")),
            Term::Pid(peer.clone()),
            Term::SmallInteger(0),
        ]),
    )
    .unwrap();

    // Drain the recorded sends (sync reply + our discover-back) so we only
    // observe the broadcast sends below.
    let ops_after_discover = sub.ops().len();

    // Local join, then local leave, of two distinct pids in the same group.
    let m1 = sub
        .spawn_local(SpawnOptions { trap_exit: false })
        .unwrap()
        .0;
    let m2 = sub
        .spawn_local(SpawnOptions { trap_exit: false })
        .unwrap()
        .0;
    pg.join(&mut sub, group("g"), m1.clone()).unwrap();
    pg.join(&mut sub, group("g"), m2.clone()).unwrap();
    pg.leave(&mut sub, &group("g"), &m1).unwrap();

    // Inspect only sends issued by the broadcasts.
    let broadcast_payloads: Vec<Term> = sub
        .ops()
        .into_iter()
        .skip(ops_after_discover)
        .filter_map(|op| match op {
            StubSubstrateOp::Send { message, .. } => Some(message),
            _ => None,
        })
        .collect();

    // No `update` (v1) tuples should appear -- the broadcast is v0.
    let v1_updates = broadcast_payloads
        .iter()
        .filter(|t| tuple_tag(t) == Some("update"))
        .count();
    assert_eq!(
        v1_updates, 0,
        "v0 peer must not receive v1 update broadcasts, got {broadcast_payloads:?}"
    );

    // We expect at least one `{join, Self, g, [m1]}` (from the first join),
    // one `{join, Self, g, [m2]}` (from the second), and one
    // `{leave, Self, [m1], [g]}` (from the leave).
    let joins: Vec<&Term> = broadcast_payloads
        .iter()
        .filter(|t| tuple_tag(t) == Some("join"))
        .collect();
    let leaves: Vec<&Term> = broadcast_payloads
        .iter()
        .filter(|t| tuple_tag(t) == Some("leave"))
        .collect();
    assert_eq!(joins.len(), 2, "two joins, got {joins:?}");
    assert_eq!(leaves.len(), 1, "one leave, got {leaves:?}");

    // Verify the join shape: `{join, Self, g, [Pid]}` (4-tuple per OTP
    // `translate_update` line 577).
    for j in &joins {
        match j {
            Term::Tuple(elems) => {
                assert_eq!(elems.len(), 4, "join is a 4-tuple");
                assert!(matches!(&elems[1], Term::Pid(p) if p == &self_pid));
                assert_eq!(&elems[2], &group("g"));
                // `[Pid]` -- single-element list.
                assert!(
                    matches!(&elems[3], Term::List { elements, tail } if elements.len() == 1 && matches!(**tail, Term::Nil)),
                    "join carries [Pid] list, got {:?}",
                    &elems[3]
                );
            }
            other => panic!("expected join tuple, got {other:?}"),
        }
    }

    // Verify the leave shape: `{leave, Self, [Pid], [Group]}` (4-tuple per OTP
    // `translate_update` line 571; Remove is a pid list, Groups is a group list).
    let leave = leaves[0];
    match leave {
        Term::Tuple(elems) => {
            assert_eq!(elems.len(), 4, "leave is a 4-tuple");
            assert!(matches!(&elems[1], Term::Pid(p) if p == &self_pid));
            // Remove = `[m1]`
            match &elems[2] {
                Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                    assert_eq!(elements.len(), 1);
                    assert!(matches!(&elements[0], Term::Pid(p) if p == &m1));
                }
                other => panic!("expected pid list, got {other:?}"),
            }
            // Groups = `[g]`
            match &elems[3] {
                Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
                    assert_eq!(elements, &vec![group("g")]);
                }
                other => panic!("expected group list, got {other:?}"),
            }
        }
        other => panic!("expected leave tuple, got {other:?}"),
    }
}

#[test]
fn v0_sync_inbound_registers_peer_snapshot() {
    // OTP `pg.erl::translate_message` (legacy `{sync, Peer, Sync}` clause):
    // normalises to `{local_data, Peer, 0, maps:from_list(Sync), GlobalView}`,
    // which `data_publisher` then handles via its v1 local_data path. The
    // host's `decode_peer_message` mirrors this -- a `{sync, ...}` term
    // decodes to `PeerMessage::LocalData { version: V0, ... }` -- and
    // `handle_peer_message` dispatches to `on_local_data`, registering the
    // peer with its snapshotted memberships.
    //
    // We feed an inbound `{sync, Peer, Proplist}` and assert the peer is
    // registered, its members appear in `get_members`, and the peer is
    // tracked with v0 version (verified via subsequent broadcast shape).
    let mut sub = stub();
    let mut pg = PgHost::with_substrate(&mut sub, scope()).unwrap();

    let peer = peer_pid("v0peer@h", 300);
    let m1 = remote_member("v0peer@h", 301);
    let m2 = remote_member("v0peer@h", 302);

    // Inbound `{sync, Peer, [{g, [m1, m2]}]}`. Unlike v1's discover-then-
    // local_data pair, OTP's legacy peer announces itself via a single sync
    // tuple (the v0 `sync` carries both peer identity and snapshot). Our
    // `on_local_data` registers an unknown peer up-front (host.rs:
    // `if !self.peers.contains_key(&peer) { register_peer(...) }`).
    let sync_term = Term::Tuple(vec![
        Term::Atom(Atom::known("sync")),
        Term::Pid(peer.clone()),
        Term::List {
            elements: vec![Term::Tuple(vec![
                group("g"),
                Term::List {
                    elements: vec![Term::Pid(m1.clone()), Term::Pid(m2.clone())],
                    tail: Box::new(Term::Nil),
                },
            ])],
            tail: Box::new(Term::Nil),
        },
    ]);
    let handled = pg.handle_peer_message(&mut sub, &sync_term).unwrap();
    assert!(
        handled,
        "sync term must be recognised as a protocol message"
    );

    // The peer is now in the peer table, and its members are visible in the
    // overlay.
    assert_eq!(pg.peers(), vec![peer.clone()], "v0 peer must be registered");
    assert_eq!(
        members_sorted(pg.get_members(&group("g"))),
        members_sorted(vec![m1.clone(), m2.clone()]),
    );
    // The group surfaces in which_groups (overlay view).
    assert!(pg.which_groups().contains(&group("g")));

    // Verify the peer was registered as V0 (not V1): any subsequent broadcast
    // bound for it must use the legacy `{join, ...}` shape, never `{update, ...}`.
    let ops_before_join = sub.ops().len();
    let local_member = sub
        .spawn_local(SpawnOptions { trap_exit: false })
        .unwrap()
        .0;
    pg.join(&mut sub, group("g"), local_member.clone()).unwrap();
    let after_join: Vec<Term> = sub
        .ops()
        .into_iter()
        .skip(ops_before_join)
        .filter_map(|op| match op {
            StubSubstrateOp::Send { message, .. } => Some(message),
            _ => None,
        })
        .collect();
    let has_v0_join = after_join.iter().any(|t| tuple_tag(t) == Some("join"));
    let has_v1_update = after_join.iter().any(|t| tuple_tag(t) == Some("update"));
    assert!(
        has_v0_join,
        "broadcast to v0-registered peer must include legacy join, got {after_join:?}"
    );
    assert!(
        !has_v1_update,
        "broadcast to v0-registered peer must not emit v1 update, got {after_join:?}"
    );
}
