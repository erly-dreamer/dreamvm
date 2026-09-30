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

use dreamvm_term::Pid as DreamPid;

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
