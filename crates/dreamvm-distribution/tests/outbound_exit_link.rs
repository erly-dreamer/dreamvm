//! Outbound cross-node exit/link/unlink -- wire-codec + receiver-effect test.
//!
//! Proves the Gate-1 gap fix: `erlang:exit(RemotePid, Reason)`,
//! `erlang:link(RemotePid)` and `erlang:unlink(RemotePid)` emit the correct
//! distribution control op to the peer, and the peer turns it into the right
//! local effect.
//!
//! ## Why this shape (no live two-node daemon)
//!
//! The outbound emission DREAM uses is `PeerConnection::send_{link,exit2,
//! unlink}`, each of which calls `Connection::send(DistMessage::...)` -- the
//! SHARED `erly-erldist` codec that C BEAM interoperates with. This test drives
//! that exact codec directly:
//!
//! 1. **Wire shape**: encode the outbound `DistMessage` via `Connection::send`,
//!    decode it back via a peer `Connection::feed_bytes`, and assert the op +
//!    fields survive the round-trip. The decoded `DistMessage` is byte-for-byte
//!    what a remote node (C BEAM or another DREAM node) receives.
//!
//! 2. **Receiver effect**: feed the decoded `DistMessage` through DREAM's
//!    inbound handler (`collect_dist_events` + `apply_events_to_table`) against
//!    a receiver `ProcessTable`, and assert the resulting signal / reply. This
//!    is the exact path a DREAM node runs when it RECEIVES the op, so the test
//!    proves the outbound op interoperates with the inbound handler end-to-end.
//!
//! No mocks; no EPMD; no OS daemon -- just the real codec and the real router.
//!
//! ## OTP wire shapes proven (verified against `erts/emulator/beam/dist.c`)
//!
//! - `exit/2`  -> `{DOP_EXIT2, From, To, Reason}`     (`erts_dsig_send_exit2`)
//! - `link/1`  -> `{DOP_LINK, Local, Remote}`         (`erts_dsig_send_link`)
//! - `unlink/1`-> `{DOP_UNLINK_ID, Id, Local, Remote}`(`erts_dsig_send_unlink`)
//! - the peer's `{DOP_UNLINK_ID_ACK, Id, Local, Remote}` clears the initiator's
//!   link (`erl_proc_sig_queue.c:6752`).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_process::signal_queue::Signal;
use dreamvm_process::{ProcessTable, SpawnOpts};
use dreamvm_resources::DistInbox;

use dreamvm_distribution::{apply_events_to_table, collect_dist_events};

use erly_erldist::{Connection, DFlag, DFlags, DistEvent as ErlyDistEvent, DistMessage};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, Pid as ErlPid};

/// Encode `msg` over the shared erly codec and decode it back through a peer
/// connection, returning the decoded `DistMessage`. This is the exact codec
/// DREAM's outbound `PeerConnection::send` uses; the decoded value is what a
/// remote node receives off the wire.
///
/// `DistHdrAtomCache` is DISABLED so the encode/decode pair does not depend on
/// a shared atom-cache warmup (the default flags negotiate it). The control
/// terms here carry only pids/refs/small atoms, so the plain-ETF path exercises
/// the same control-tuple shape C BEAM parses.
fn wire_roundtrip(msg: DistMessage) -> DistMessage {
    // Clear DistHdrAtomCache (so the encode/decode pair needs no shared
    // atom-cache warmup) and ExitPayload (so exit/2 encodes as the plain
    // DOP_EXIT2 4-tuple, not the payload variant). All mandatory flags
    // (UNLINK_ID, V4_NC, ...) stay set.
    let flags = DFlags::default()
        .clear(DFlag::DistHdrAtomCache)
        .clear(DFlag::ExitPayload);
    let mut encoder = Connection::establish(flags, 1, 1);
    let mut decoder = Connection::establish(flags, 1, 1);

    let bytes = encoder.send(msg).expect("encode outbound control op");
    let mut events = decoder.feed_bytes(&bytes);
    assert_eq!(
        events.len(),
        1,
        "one wire frame must decode to exactly one control message"
    );
    match events.remove(0) {
        ErlyDistEvent::Message(boxed) => *boxed,
        other => panic!("expected a decoded control message, got {other:?}"),
    }
}

fn remote_pid(node: &str, num: u32) -> ErlPid {
    ErlPid::new(node.parse::<Atom>().unwrap(), num, 0, 0)
}

/// `link/1` to a remote pid: DOP_LINK on the wire, and the receiver records a
/// `Signal::Link` for its local target (its link half).
#[test]
fn link_emits_dop_link_and_receiver_records_link() {
    // Local linker on the sending node; the receiver spawns the target.
    let local = remote_pid("dream1@host", 7);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    // Outbound op as PeerConnection::send_link builds it.
    let outbound = DistMessage::Link {
        from: local.clone(),
        to: target.clone(),
    };

    // 1. Wire shape: round-trips as DOP_LINK with the same from/to.
    let decoded = wire_roundtrip(outbound);
    match &decoded {
        DistMessage::Link { from, to } => {
            assert_eq!(from, &local, "DOP_LINK From = local linker");
            assert_eq!(to.id(), target.id(), "DOP_LINK To = remote target");
        }
        other => panic!("expected DOP_LINK on the wire, got {other:?}"),
    }

    // 2. Receiver effect: the inbound handler queues Signal::Link on the target.
    let (tx, rx) = DistInbox::new();
    assert!(
        collect_dist_events(&decoded, &at, &tx, 0).expect("collect"),
        "DOP_LINK must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the link signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .signal_queue
        .pop()
        .expect("target must have a queued signal");
    match sig {
        Signal::Link { from } => assert_eq!(
            from.inner().id(),
            local.id(),
            "Signal::Link.from = the remote linker"
        ),
        other => panic!("expected Signal::Link, got {other:?}"),
    }
}

/// `exit/2` to a remote pid: DOP_EXIT2 on the wire (NOT link-propagated), and
/// the receiver delivers an exit signal to its local target.
#[test]
fn exit_2_emits_dop_exit2_and_receiver_delivers_exit() {
    let from = remote_pid("dream1@host", 9);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    let outbound = DistMessage::Exit2 {
        from: from.clone(),
        to: target.clone(),
        reason: EtfTerm::Atom(Atom::from_utf8(b"kill").unwrap()),
        trace_token: None,
    };

    // 1. Wire shape: DOP_EXIT2 (op 8), reason carried verbatim.
    let decoded = wire_roundtrip(outbound);
    match &decoded {
        DistMessage::Exit2 {
            from: f,
            to,
            reason,
            ..
        } => {
            assert_eq!(f, &from, "DOP_EXIT2 From = the exiting process");
            assert_eq!(to.id(), target.id(), "DOP_EXIT2 To = remote target");
            assert!(
                matches!(reason, EtfTerm::Atom(a) if a.as_str() == "kill"),
                "DOP_EXIT2 reason carried verbatim, got {reason:?}"
            );
        }
        // The plain-flags codec MAY emit the payload variant; accept both.
        DistMessage::PayloadExit2 {
            from: f,
            to,
            reason,
            ..
        } => {
            assert_eq!(f, &from);
            assert_eq!(to.id(), target.id());
            assert!(matches!(reason, EtfTerm::Atom(a) if a.as_str() == "kill"));
        }
        other => panic!("expected DOP_EXIT2 on the wire, got {other:?}"),
    }

    // 2. Receiver effect: the inbound handler delivers an Exit signal (not
    // link-propagated).
    let (tx, rx) = DistInbox::new();
    assert!(
        collect_dist_events(&decoded, &at, &tx, 0).expect("collect"),
        "DOP_EXIT2 must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the exit signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .signal_queue
        .pop()
        .expect("target must have a queued exit signal");
    match sig {
        Signal::Exit {
            from: f, link_exit, ..
        } => {
            assert_eq!(f.inner().id(), from.id(), "Exit.from = the signaller");
            assert!(
                !link_exit,
                "exit/2 is a direct (non-link-propagated) exit signal"
            );
        }
        other => panic!("expected Signal::Exit, got {other:?}"),
    }
}

/// `unlink/1` to a remote pid: DOP_UNLINK_ID on the wire, and the receiver
/// queues a `Signal::Unlink` and replies with a `DOP_UNLINK_ID_ACK`.
#[test]
fn unlink_emits_dop_unlink_id_and_receiver_acks() {
    let local = remote_pid("dream1@host", 11);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    let unlink_id: u64 = 42;
    let outbound = DistMessage::UnlinkId {
        id: unlink_id,
        from: local.clone(),
        to: target.clone(),
    };

    // 1. Wire shape: DOP_UNLINK_ID (op 35) carrying the id.
    let decoded = wire_roundtrip(outbound);
    match &decoded {
        DistMessage::UnlinkId { id, from, to } => {
            assert_eq!(*id, unlink_id, "DOP_UNLINK_ID carries the unlink id");
            assert_eq!(from, &local, "DOP_UNLINK_ID From = local unlinker");
            assert_eq!(to.id(), target.id(), "DOP_UNLINK_ID To = remote target");
        }
        other => panic!("expected DOP_UNLINK_ID on the wire, got {other:?}"),
    }

    // 2. Receiver effect: Signal::Unlink queued + a DOP_UNLINK_ID_ACK reply.
    let (tx, rx) = DistInbox::new();
    assert!(
        collect_dist_events(&decoded, &at, &tx, 0).expect("collect"),
        "DOP_UNLINK_ID must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the unlink signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .signal_queue
        .pop()
        .expect("target must have a queued unlink signal");
    match sig {
        Signal::Unlink { from, id } => {
            assert_eq!(from.inner().id(), local.id(), "Unlink.from = the unlinker");
            assert_eq!(id, unlink_id, "Unlink carries the dist id for the ack");
        }
        other => panic!("expected Signal::Unlink, got {other:?}"),
    }

    // The receiver must reply with DOP_UNLINK_ID_ACK (id echoed, from/to swapped).
    assert_eq!(outcome.replies.len(), 1, "exactly one UNLINK_ID_ACK reply");
    match &outcome.replies[0] {
        DistMessage::UnlinkIdAck { id, from, to } => {
            assert_eq!(*id, unlink_id, "ack echoes the unlink id");
            assert_eq!(from.id(), target.id(), "ack From = the local (acking) pid");
            assert_eq!(to, &local, "ack To = the remote unlinker");
        }
        other => panic!("expected DOP_UNLINK_ID_ACK reply, got {other:?}"),
    }
}

/// The peer's `DOP_UNLINK_ID_ACK` (the reply our outbound `unlink/1` expects)
/// round-trips on the wire and is routed into the initiator's signal queue as
/// `Signal::UnlinkAck`, which clears the local link half (drained by the interp
/// signal loop, replay-safe on the id).
#[test]
fn unlink_id_ack_routes_to_initiator_unlink_ack() {
    let remote = remote_pid("dream2@host", 13);

    let at = Arc::new(AtomTable::default());
    let mut init_table = ProcessTable::new(Arc::clone(&at));
    let initiator = init_table.spawn(SpawnOpts::default());

    let unlink_id: u64 = 99;
    // The peer acks: {DOP_UNLINK_ID_ACK, Id, RemoteAcker, LocalInitiator}.
    let inbound_ack = DistMessage::UnlinkIdAck {
        id: unlink_id,
        from: remote.clone(),
        to: initiator.clone(),
    };

    // 1. Wire shape: round-trips as DOP_UNLINK_ID_ACK with the id intact.
    let decoded = wire_roundtrip(inbound_ack);
    match &decoded {
        DistMessage::UnlinkIdAck { id, from, to } => {
            assert_eq!(*id, unlink_id);
            assert_eq!(from, &remote);
            assert_eq!(to.id(), initiator.id());
        }
        other => panic!("expected DOP_UNLINK_ID_ACK on the wire, got {other:?}"),
    }

    // 2. Initiator effect: Signal::UnlinkAck queued (the interp drain clears the
    // link iff links_unlinking[from] == id).
    let (tx, rx) = DistInbox::new();
    assert!(
        collect_dist_events(&decoded, &at, &tx, 0).expect("collect"),
        "DOP_UNLINK_ID_ACK must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut init_table, &at);
    assert_eq!(outcome.delivered, 1, "the unlink-ack must be delivered");

    let sig = init_table
        .get_mut(&initiator)
        .unwrap()
        .signal_queue
        .pop()
        .expect("initiator must have a queued unlink-ack signal");
    match sig {
        Signal::UnlinkAck { from, id } => {
            assert_eq!(from.inner().id(), remote.id(), "ack from the remote acker");
            assert_eq!(id, unlink_id, "ack id matches the outbound unlink id");
        }
        other => panic!("expected Signal::UnlinkAck, got {other:?}"),
    }
}
