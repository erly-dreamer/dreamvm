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

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::Arc;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_atom_table::AtomTable;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::signal_queue::Signal;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_resources::DistInbox;
use dreamvm_term::Pid as DreamPid;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_distribution::{apply_events_to_table, collect_dist_events};

use erly_erldist::{Connection, DFlag, DFlags, DistEvent as ErlyDistEvent, DistMessage};
use erly_etf::Term as EtfTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::NodeName;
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn link_emits_dop_link_and_receiver_records_link() {
    // Local linker on the sending node; the receiver spawns the target.
    let local = remote_pid("dream1@host", 7);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    // Outbound op as PeerConnection::send_link builds it.
    let outbound = DistMessage::Link {
        from: local.clone(),
        to: target.to_erly(),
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
    let (tx, rx) = DistInbox::new_in_domain(recv_table.identity_domain().clone());
    assert!(
        collect_dist_events(&decoded, &at, &tx, &NodeName::parse("dream1@host").unwrap(),)
            .expect("collect"),
        "DOP_LINK must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the link signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .inbox
        .next_signal()
        .expect("target must have a queued signal");
    match sig {
        Signal::Link { from, .. } => assert_eq!(
            from.to_erly().id(),
            local.id(),
            "Signal::Link.from = the remote linker"
        ),
        other => panic!("expected Signal::Link, got {other:?}"),
    }
}

/// `exit/2` to a remote pid: DOP_EXIT2 on the wire (NOT link-propagated), and
/// the receiver delivers an exit signal to its local target.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn exit_2_emits_dop_exit2_and_receiver_delivers_exit() {
    let from = remote_pid("dream1@host", 9);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    let outbound = DistMessage::Exit2 {
        from: from.clone(),
        to: target.to_erly(),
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
    let (tx, rx) = DistInbox::new_in_domain(recv_table.identity_domain().clone());
    assert!(
        collect_dist_events(&decoded, &at, &tx, &NodeName::parse("dream1@host").unwrap(),)
            .expect("collect"),
        "DOP_EXIT2 must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the exit signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .inbox
        .next_signal()
        .expect("target must have a queued exit signal");
    match sig {
        Signal::Exit {
            from: f, link_exit, ..
        } => {
            assert_eq!(f.to_erly().id(), from.id(), "Exit.from = the signaller");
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn unlink_emits_dop_unlink_id_and_receiver_acks() {
    let local = remote_pid("dream1@host", 11);

    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    let target = recv_table.spawn(SpawnOpts::default());

    let unlink_id: u64 = 42;
    let outbound = DistMessage::UnlinkId {
        id: unlink_id,
        from: local.clone(),
        to: target.to_erly(),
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
    let (tx, rx) = DistInbox::new_in_domain(recv_table.identity_domain().clone());
    assert!(
        collect_dist_events(&decoded, &at, &tx, &NodeName::parse("dream1@host").unwrap(),)
            .expect("collect"),
        "DOP_UNLINK_ID must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(outcome.delivered, 1, "the unlink signal must be delivered");

    let sig = recv_table
        .get_mut(&target)
        .unwrap()
        .inbox
        .next_signal()
        .expect("target must have a queued unlink signal");
    match sig {
        Signal::Unlink { from, id } => {
            assert_eq!(
                from.to_erly().id(),
                local.id(),
                "Unlink.from = the unlinker"
            );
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
#[cfg(not(feature = "term-heap-kernel-migration"))]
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
        to: initiator.to_erly(),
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
    let (tx, rx) = DistInbox::new_in_domain(init_table.identity_domain().clone());
    assert!(
        collect_dist_events(&decoded, &at, &tx, &NodeName::parse("dream2@host").unwrap(),)
            .expect("collect"),
        "DOP_UNLINK_ID_ACK must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut init_table, &at);
    assert_eq!(outcome.delivered, 1, "the unlink-ack must be delivered");

    let sig = init_table
        .get_mut(&initiator)
        .unwrap()
        .inbox
        .next_signal()
        .expect("initiator must have a queued unlink-ack signal");
    match sig {
        Signal::UnlinkAck { from, id } => {
            assert_eq!(
                from.to_erly().id(),
                remote.id(),
                "ack from the remote acker"
            );
            assert_eq!(id, unlink_id, "ack id matches the outbound unlink id");
        }
        other => panic!("expected Signal::UnlinkAck, got {other:?}"),
    }
}

/// Reverse link-death back-propagation (the Gate-1 e2e gap fix): when a LOCAL
/// process that a remote node linked to DIES, the node must back-propagate
/// `{DOP_EXIT, DeadPid, RemoteLinker, Reason}` to that peer, and the peer turns
/// it into a LINK-propagated exit signal on its linker -- matching C BEAM's
/// `{'EXIT', Target, boom}` (`dist_remote_link_exit_propagation_matching_c_beam`
/// oracle = `boom`).
///
/// Drives the EXACT outbound source the daemon uses on local death:
/// `DistLinkTable::links_to_notify`, which `DreamNode::flush_local_link_exit` ->
/// `PeerConnection::notify_local_exit` calls to build the per-peer `DOP_EXIT`.
/// Before the fix, `ProcessTable::exit_process` skipped the external link pid so
/// no `PendingDistLinkExit` was queued and this DOP_EXIT was never sent.
///
/// OTP: `erts_proc_exit_handle_link` (`erl_process.c:14068`) ->
/// `dist.c::erts_dsig_send_exit_tt` (`dist.c:1715`) -- `{DOP_EXIT, Local,
/// Remote, Reason}`, the LINK-death op (NOT `DOP_EXIT2`, which `exit/2` uses).
/// There is no `erts_dsig_send_link_exit` in OTP 29's `erts/` tree, and
/// `erts_proc_sig_send_dist_link_exit` is the inbound counterpart; earlier
/// revisions of this comment named both as the emitter.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn local_death_emits_reverse_dop_exit_and_receiver_link_exits() {
    use dreamvm_distribution::DistLinkTable;

    // The dead local process (on the node whose process just died) and the
    // remote linker that linked to it (lives on the receiving peer).
    let dead_local = DreamPid::external(remote_pid("dream1@host", 21));
    let remote_linker = remote_pid("dream2@host", 23);

    // The connection-level dist_links table records the inbound DOP_LINK half
    // exactly as the router does when the peer linked to our process.
    let mut links = DistLinkTable::new();
    links.insert(dead_local.clone(), remote_linker.clone());

    // The dead process exits with reason `boom`. `links_to_notify` is the exact
    // call `notify_local_exit` makes to build the reverse DOP_EXIT fan-out.
    let reason = EtfTerm::Atom(Atom::from_utf8(b"boom").unwrap());
    let mut outbound = links.links_to_notify(&dead_local, &reason, false, None);
    assert_eq!(
        outbound.len(),
        1,
        "one reverse DOP_EXIT must be produced per remote linker of the dead pid"
    );
    let outbound = outbound.remove(0);

    // 1. Wire shape: DOP_EXIT (op 3) -- link-death, NOT DOP_EXIT2.
    let decoded = wire_roundtrip(outbound);
    match &decoded {
        DistMessage::Exit {
            from,
            to,
            reason: r,
            ..
        } => {
            assert_eq!(
                from.id(),
                dead_local.id(),
                "DOP_EXIT From = the dead local process"
            );
            assert_eq!(
                to.id(),
                remote_linker.id(),
                "DOP_EXIT To = the remote linker"
            );
            assert!(
                matches!(r, EtfTerm::Atom(a) if a.as_str() == "boom"),
                "DOP_EXIT carries the exit reason verbatim, got {r:?}"
            );
        }
        other => panic!("expected DOP_EXIT (link-death) on the wire, got {other:?}"),
    }

    // 2. Receiver effect: the peer's inbound handler delivers a LINK-propagated
    // exit signal to its linker -- the `boom` the C BEAM oracle observes.
    let at = Arc::new(AtomTable::default());
    let mut recv_table = ProcessTable::new(Arc::clone(&at));
    // The linker process lives on the receiving peer; spawn it so the inbound
    // DOP_EXIT has a live local target to deliver to.
    let linker = recv_table.spawn(SpawnOpts::default());
    // Re-key the decoded To onto the spawned linker (the wire To is by-id; the
    // router resolves it to the local pid). Rebuild the inbound message with the
    // receiver's actual linker pid as the target.
    let inbound = DistMessage::Exit {
        from: dead_local.to_erly(),
        to: linker.to_erly(),
        reason,
        trace_token: None,
    };

    let (tx, rx) = DistInbox::new_in_domain(recv_table.identity_domain().clone());
    assert!(
        collect_dist_events(&inbound, &at, &tx, &NodeName::parse("dream1@host").unwrap(),)
            .expect("collect"),
        "DOP_EXIT must push a DistEvent"
    );
    drop(tx);
    let outcome = apply_events_to_table(rx.drain(), &mut recv_table, &at);
    assert_eq!(
        outcome.delivered, 1,
        "the link exit signal must be delivered"
    );

    let sig = recv_table
        .get_mut(&linker)
        .unwrap()
        .inbox
        .next_signal()
        .expect("the linker must have a queued exit signal");
    match sig {
        Signal::Exit {
            from: f, link_exit, ..
        } => {
            assert_eq!(
                f.to_erly().id(),
                dead_local.id(),
                "Exit.from = the dead process"
            );
            assert!(
                link_exit,
                "remote process death is a LINK-propagated exit (DOP_EXIT), \
                 so the linker's trap_exit sees {{'EXIT', Target, boom}}"
            );
        }
        other => panic!("expected a link-propagated Signal::Exit, got {other:?}"),
    }
}

/// The dying process's sequential-trace token rides the reverse link-death
/// exit onto the wire, and the peer decodes it back off the wire.
///
/// This is the codec-level half of the unit assertions in
/// `dist_link_table.rs`: a `trace_token` on the decoded `DistMessage::Exit`
/// can only have come from `DOP_EXIT_TT` (op 13), because the plain `DOP_EXIT`
/// (op 3) control tuple has no slot for one. So the round-trip proves the
/// opcode, not just the field.
///
/// OTP: `erts_dsig_send_exit_tt` (`dist.c:1715`) under `have_seqtrace(token)`
/// calls `seq_trace_update_serial(c_p)` + `seq_trace_output_exit(...)` and then
/// builds `TUPLE5(DOP_EXIT_TT, local, remote, token, reason)`; without a token
/// it builds the `TUPLE4(DOP_EXIT, ...)` this file's other test proves. Every
/// caller passes the dying process's live `SEQ_TRACE_TOKEN(c_p)`
/// (`erl_process.c:14030` and `erl_process.c:14131`).
#[test]
fn local_death_of_a_traced_process_emits_dop_exit_tt() {
    use dreamvm_distribution::DistLinkTable;

    let dead_local = DreamPid::external(remote_pid("dream1@host", 21));
    let remote_linker = remote_pid("dream2@host", 23);

    let mut links = DistLinkTable::new();
    links.insert(dead_local.clone(), remote_linker.clone());

    // The wire token shape `{Flags, Label, Serial, Sender, LastCnt}`: SEND
    // flag set, label 7, serial 3 (post `seq_trace_update_serial`) with
    // lastcnt 2, sender = the dying process.
    let token = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x01),
        EtfTerm::SmallInteger(7),
        EtfTerm::SmallInteger(3),
        EtfTerm::Pid(dead_local.to_erly()),
        EtfTerm::SmallInteger(2),
    ]);
    let reason = EtfTerm::Atom(Atom::from_utf8(b"boom").unwrap());

    let mut outbound = links.links_to_notify(&dead_local, &reason, false, Some(&token));
    assert_eq!(outbound.len(), 1);

    match wire_roundtrip(outbound.remove(0)) {
        DistMessage::Exit {
            from,
            to,
            reason: r,
            trace_token: Some(got),
        } => {
            assert_eq!(from.id(), dead_local.id());
            assert_eq!(to.id(), remote_linker.id());
            assert!(matches!(r, EtfTerm::Atom(ref a) if a.as_str() == "boom"));
            assert_eq!(
                got, token,
                "the token survives the wire round-trip verbatim, all five fields"
            );
        }
        other => panic!("expected DOP_EXIT_TT carrying the token, got {other:?}"),
    }
}

/// NEGATIVE GUARD -- monitor death from the same traced process stays on the
/// tokenless opcode.
///
/// `erts_dsig_send_m_exit` (`dist.c:1498`) has no token parameter, and OTP
/// defines no `_TT` variant of either `DOP_MONITOR_P_EXIT` (21) or
/// `DOP_PAYLOAD_MONITOR_P_EXIT` (28). A refactor that "makes the exit paths
/// symmetric" by threading the link path's token through
/// `DistMonitorTable::monitors_to_notify` would put a frame on the wire that no
/// OTP node emits; this test is what stops it. The link half of the same
/// process's death is asserted to carry the token in the same run, so a change
/// that drops tokens everywhere cannot pass by making the negative trivially
/// true.
#[test]
fn monitor_death_of_a_traced_process_stays_on_the_tokenless_opcode() {
    use dreamvm_distribution::{DistLinkTable, DistMonitorTable};
    use erly_erldist::MonitorTarget;
    use erly_symbols::Ref as ErlRef;

    let dead_local = DreamPid::external(remote_pid("dream1@host", 21));
    let watcher = remote_pid("dream2@host", 23);
    let mref = ErlRef::new("dream1@host".parse::<Atom>().unwrap(), 0, &[7]).unwrap();
    let reason = EtfTerm::Atom(Atom::from_utf8(b"boom").unwrap());
    let token = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x01),
        EtfTerm::SmallInteger(7),
        EtfTerm::SmallInteger(3),
        EtfTerm::Pid(dead_local.to_erly()),
        EtfTerm::SmallInteger(2),
    ]);

    // The same peer holds both a link to and a monitor on the dying process.
    let mut links = DistLinkTable::new();
    links.insert(dead_local.clone(), watcher.clone());
    let mut monitors = DistMonitorTable::new();
    monitors.insert(mref.clone(), dead_local.clone(), watcher.clone());

    // Precondition: the link half really is carrying a token this run.
    let mut link_out = links.links_to_notify(&dead_local, &reason, false, Some(&token));
    assert!(
        matches!(
            wire_roundtrip(link_out.remove(0)),
            DistMessage::Exit {
                trace_token: Some(_),
                ..
            }
        ),
        "precondition: the link-death half emits DOP_EXIT_TT"
    );

    // The monitor half: `monitors_to_notify` accepts no token, and the wire
    // form it produces has no place to put one.
    let mut monitor_out = monitors.monitors_to_notify(&dead_local, &reason, false);
    assert_eq!(monitor_out.len(), 1);
    match wire_roundtrip(monitor_out.remove(0)) {
        DistMessage::MonitorPExit {
            from,
            to,
            ref_,
            reason: r,
        } => {
            assert!(matches!(from, MonitorTarget::Pid(p) if p.id() == dead_local.id()));
            assert_eq!(to.id(), watcher.id());
            assert_eq!(ref_, mref);
            assert!(matches!(r, EtfTerm::Atom(ref a) if a.as_str() == "boom"));
        }
        other => panic!("expected the tokenless DOP_MONITOR_P_EXIT, got {other:?}"),
    }
}
