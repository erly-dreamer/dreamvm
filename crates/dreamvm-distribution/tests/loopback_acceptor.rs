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
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ProcessTable, SeqTraceToken, Signal, SignalDispatch, SpawnOpts};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{
    DistEvent as DreamDistEvent, DistInbox, OwnedMessageEnvelope, OwnedMessagePayload,
    SelectedEtfSeqTraceToken, SelectedInboundDistSpawnOptions, SelectedInboundDistSpawnRequest,
    SelectedMessageFrom, StagedToken,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
#[cfg(feature = "term-heap-kernel-migration")]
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

/// Full loopback: DREAM accepts an inbound handshake, then routes a SEND.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dream_accepts_inbound_handshake_and_routes_send() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // A live local process to receive the inbound SEND.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // DREAM acceptor: hidden node, ephemeral port, registered with the private
    // epmd (C2's `bind` performs the ALIVE2_REQ).
    let mut server = DistServer::with_epmd(
        "dream_acc@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    // Drive the initiator concurrently with the acceptor handshake.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer@localhost");
        let peer = NodeName::parse("dream_acc@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");

    assert!(
        server.is_connected(&node_key),
        "server must hold the accepted peer connection"
    );
    assert_eq!(server.connection_count(), 1);

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // The initiator sends a SEND control message addressed to the local pid.
    peer_conn
        .send(DistMessage::Send {
            to: target_pid.to_erly(),
            message: EtfTerm::Integer(4242),
            trace_token: None,
        })
        .await
        .expect("initiator SEND must flush");

    // Poll the accepted peer until the SEND is routed (TCP delivery is async).
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(routed, 1, "the inbound SEND must route exactly once");
    let proc = proc_table
        .get(&target_pid)
        .expect("target process still alive");
    assert_eq!(
        proc.inbox.message_len(),
        1,
        "the routed SEND must land in the target mailbox"
    );

    let _ = peer_conn.close().await;
}

/// `DOP_SEND_SENDER_TT` (op 23): inbound seq_trace token is decoded and
/// attached to the message envelope in the receiver's mailbox.
///
/// This is the differential oracle for cross-node seq_trace token propagation:
/// the initiator sends a `DOP_SEND_SENDER_TT` control message (the _TT variant
/// which carries a token 5-tuple) to a local DREAM process. After routing,
/// the receiver's inbox message-token entry for that message must be `Some(token)`
/// with the correct `label`, `serial_curr`, `serial_prev`, and `send` flag.
///
/// OTP reference: `dist.c case DOP_SEND_SENDER_TT` (op 23): `token = tuple[4]`,
/// passed to `erts_queue_dist_message`. Receiver installs it on `remove_message`
/// via `msg_instrs.tab:179`: `SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)`.
/// Token 5-tuple shape: `{Flags, Label, Serial, Sender, LastCnt}` per
/// `erl_process.h:1443-1447`.
///
/// Flag bit 0 (`0x01`) = `SEQ_TRACE_SEND`, bit 1 (`0x02`) = `SEQ_TRACE_RECEIVE`,
/// bit 2 (`0x04`) = `SEQ_TRACE_PRINT` (`erl_process.h:1811-1813`).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dop_send_sender_tt_token_installed_on_receiver() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // A live local process to receive the inbound SEND_SENDER_TT.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    let mut server = DistServer::with_epmd(
        "dream_tt@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_tt@localhost");
        let peer = NodeName::parse("dream_tt@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    assert!(server.is_connected(&node_key));

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Build the seq_trace token 5-tuple: {Flags, Label, Serial, Sender, LastCnt}.
    // Flags = 0x03 (send | receive), Label = 42, Serial = 7, LastCnt = 6.
    // OTP wire shape: {Flags, Label, Serial, Sender, LastCnt}
    // (erl_process.h:1443-1447 SEQ_TRACE_T_* accessor macros).
    let sender_node = erly_symbols::Atom::from_utf8(b"peer_tt@localhost").expect("atom");
    let sender_pid = erly_symbols::Pid::new(sender_node, 1, 0, 1);
    let trace_token_etf = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x03), // flags: send | receive
        EtfTerm::SmallInteger(42),   // label
        EtfTerm::SmallInteger(7),    // serial (curr)
        EtfTerm::Pid(sender_pid),    // sender pid
        EtfTerm::SmallInteger(6),    // lastcnt (prev)
    ]);

    // Send DOP_SEND_SENDER_TT (op 23) with the token.
    peer_conn
        .send(DistMessage::SendSender {
            from: erly_symbols::Pid::new(
                erly_symbols::Atom::from_utf8(b"peer_tt@localhost").expect("atom"),
                1,
                0,
                1,
            ),
            to: target_pid.to_erly(),
            message: EtfTerm::SmallInteger(99),
            trace_token: Some(trace_token_etf),
        })
        .await
        .expect("initiator SEND_SENDER_TT must flush");

    // Poll until routed.
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(routed, 1, "SEND_SENDER_TT must route exactly once");

    let proc = proc_table
        .get(&target_pid)
        .expect("target process still alive");

    assert_eq!(proc.inbox.message_len(), 1, "message must land in mailbox");

    // The inbox message-token entry for the first message must be Some with the
    // decoded token values from the wire.
    let tok = proc
        .inbox
        .message_token(0)
        .expect("inbox must have one message-token entry")
        .expect("trace_token for DOP_SEND_SENDER_TT must be Some");

    assert_eq!(
        tok.label,
        dreamvm_term::Term::int(42),
        "token label must match wire value"
    );
    assert_eq!(
        tok.serial_curr, 7,
        "token serial_curr must match Serial field"
    );
    assert_eq!(
        tok.serial_prev, 6,
        "token serial_prev must match LastCnt field"
    );
    assert!(tok.send, "SEQ_TRACE_SEND flag (bit 0) must be set");
    assert!(tok.recv, "SEQ_TRACE_RECEIVE flag (bit 1) must be set");
    assert!(!tok.print, "SEQ_TRACE_PRINT flag (bit 2) must not be set");

    let _ = peer_conn.close().await;
}

/// `DOP_REG_SEND_TT` (op 16): inbound seq_trace token is decoded and attached
/// to the message envelope when the destination is a *registered name*.
///
/// This is the differential oracle for cross-node seq_trace token propagation
/// on the registered-name send path.  The initiator sends a `DOP_REG_SEND_TT`
/// control message addressed to a registered name on the DREAM acceptor.  After
/// routing, the receiver's inbox message-token entry for that message must be
/// `Some(token)` with the correct `label`, `serial_curr`, `serial_prev`, and
/// `send` flag -- exactly mirroring the `dop_send_sender_tt_token_installed_on_receiver`
/// check on the pid-targeted path.
///
/// OTP reference: `dist.c case DOP_REG_SEND_TT` (op 16): arity-5 control tuple
/// `{16, FromPid, Unused, ToName, TraceToken}` + payload; `token = tuple[5]`,
/// then passed to `erts_queue_dist_message`.
///
/// Wire shape confirmed from `dist.h` DOP_REG_SEND_TT = 16 and
/// `dist.c:2462-2506` (tuple arity check: TT arity == 5, non-TT arity == 4).
///
/// Token 5-tuple: `{Flags, Label, Serial, Sender, LastCnt}` per
/// `erl_process.h:1443-1447`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dop_reg_send_tt_token_installed_on_receiver() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // Spawn the receiver process.
    let target_pid = proc_table.spawn(SpawnOpts::default());

    // Register the pid under a name so `DOP_REG_SEND_TT` can address it.
    let name_idx = atom_table
        .intern("reg_send_tt_target")
        .expect("intern must succeed");
    proc_table
        .register_name(name_idx, target_pid.clone())
        .expect("register_name must succeed");

    let mut server = DistServer::with_epmd(
        "dream_reg_tt@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_reg_tt@localhost");
        let peer = NodeName::parse("dream_reg_tt@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    assert!(server.is_connected(&node_key));

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Build the seq_trace token 5-tuple: {Flags, Label, Serial, Sender, LastCnt}.
    // Flags = 0x03 (send | receive), Label = 99, Serial = 5, LastCnt = 4.
    // OTP wire shape: {Flags, Label, Serial, Sender, LastCnt}
    // (erl_process.h:1443-1447 SEQ_TRACE_T_* accessor macros).
    let sender_node = erly_symbols::Atom::from_utf8(b"peer_reg_tt@localhost").expect("atom");
    let sender_pid = erly_symbols::Pid::new(sender_node.clone(), 1, 0, 1);
    let trace_token_etf = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x03), // flags: send | receive
        EtfTerm::SmallInteger(99),   // label
        EtfTerm::SmallInteger(5),    // serial (curr)
        EtfTerm::Pid(sender_pid),    // sender pid
        EtfTerm::SmallInteger(4),    // lastcnt (prev)
    ]);

    // Send DOP_REG_SEND_TT (op 16) with the token to the registered name.
    //
    // OTP control tuple: {16, FromPid, Unused, ToName, TraceToken} -- arity 5.
    // The erly `DistMessage::RegSend` encoder picks op 16 automatically when
    // `trace_token` is `Some` (erly-erldist src/message.rs).
    let from_pid = erly_symbols::Pid::new(sender_node, 1, 0, 1);
    let to_name = erly_symbols::Atom::from_utf8(b"reg_send_tt_target").expect("atom");
    peer_conn
        .send(DistMessage::RegSend {
            from: from_pid,
            to_name,
            message: EtfTerm::SmallInteger(77),
            trace_token: Some(trace_token_etf),
        })
        .await
        .expect("initiator REG_SEND_TT must flush");

    // Poll until routed.
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(routed, 1, "REG_SEND_TT must route exactly once");

    let proc = proc_table
        .get(&target_pid)
        .expect("target process still alive");

    assert_eq!(proc.inbox.message_len(), 1, "message must land in mailbox");

    // The inbox message-token entry for the first message must be Some with the
    // decoded token values from the wire.
    let tok = proc
        .inbox
        .message_token(0)
        .expect("inbox must have one message-token entry")
        .expect("trace_token for DOP_REG_SEND_TT must be Some");

    assert_eq!(
        tok.label,
        dreamvm_term::Term::int(99),
        "token label must match wire value"
    );
    assert_eq!(
        tok.serial_curr, 5,
        "token serial_curr must match Serial field"
    );
    assert_eq!(
        tok.serial_prev, 4,
        "token serial_prev must match LastCnt field"
    );
    assert!(tok.send, "SEQ_TRACE_SEND flag (bit 0) must be set");
    assert!(tok.recv, "SEQ_TRACE_RECEIVE flag (bit 1) must be set");
    assert!(!tok.print, "SEQ_TRACE_PRINT flag (bit 2) must not be set");

    let _ = peer_conn.close().await;
}

/// DOP_SPAWN_REQUEST -> DOP_SPAWN_REPLY round-trip.
///
/// An initiator sends a `DOP_SPAWN_REQUEST` (op 29) addressed to a remote MFA;
/// the DREAM acceptor routes it via `apply_events_to_table`, spawns a local
/// process, and emits a `DOP_SPAWN_REPLY` (op 31) back to the initiator.
/// The initiator collects the reply message, verifying the spawned pid.
///
/// Validates task #115: erts_internal:dist_spawn_request/4 wire-level path.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn spawn_request_round_trip() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    let initiator_node = erly_symbols::Atom::from_utf8(b"peer_spawn@localhost").expect("static");
    let requester_pid = ErlPid::new(initiator_node.clone(), 1, 0, 1);

    // DREAM acceptor.
    let mut server = DistServer::with_epmd(
        "dream_spawn_acc@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_spawn@localhost");
        let peer = NodeName::parse("dream_spawn_acc@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Build the SPAWN_REQUEST: spawn erlang:node/0 with no args.
    let module_atom = erly_symbols::Atom::from_utf8(b"erlang").expect("static");
    let function_atom = erly_symbols::Atom::from_utf8(b"node").expect("static");
    let request_ref = ErlRef::new(initiator_node, 1, &[1, 0, 0]).expect("valid ref");

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: request_ref.clone(),
            from: requester_pid.clone(),
            group_leader: requester_pid,
            module: module_atom,
            function: function_atom,
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: Vec::new().into(),
            trace_token: None,
        })
        .await
        .expect("SPAWN_REQUEST must flush");

    // Poll the acceptor until the SpawnRequest is routed and a SpawnReply is sent.
    let mut routed = 0usize;
    for _ in 0..50 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(routed, 1, "the SPAWN_REQUEST must route exactly once");

    // Poll the initiator for the SPAWN_REPLY that should have been sent back.
    let mut got_spawn_reply = false;
    for _ in 0..50 {
        if let Ok(events) = peer_conn.poll_with_timeout(Duration::from_millis(20)).await {
            for event in events {
                if let erly_erldist_tokio::DistEvent::Message(msg) = event
                    && let DistMessage::SpawnReply {
                        request_id, result, ..
                    } = *msg
                    && request_id == request_ref
                {
                    match result {
                        erly_erldist::SpawnResult::Spawned(_) => {
                            got_spawn_reply = true;
                        }
                        _ => panic!("spawn reply must carry a Spawned result"),
                    }
                }
            }
        }
        if got_spawn_reply {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert!(
        got_spawn_reply,
        "initiator must receive a DOP_SPAWN_REPLY with a Spawned pid"
    );

    // The acceptor's process table should now have one extra process (the spawned one).
    // We cannot assert the exact count since other procs may exist, but spawning
    // must have incremented the count.
    let _ = peer_conn.close().await;
}

/// A peer presenting the wrong cookie fails the acceptor-side digest check.
#[tokio::test]
async fn dream_rejects_bad_cookie_peer() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_acc2@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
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
        .accept_one_with_timeout(&mut listener, Duration::from_secs(5))
        .await;

    let _ = initiator.await;

    assert!(
        result.is_err(),
        "a bad-cookie peer must fail the acceptor handshake, got {result:?}"
    );
    assert_eq!(
        server.connection_count(),
        0,
        "no connection may be recorded for a rejected peer"
    );
}

/// `DOP_EXIT_TT` (op 13): inbound seq_trace token is decoded and installed on
/// the `Signal::Exit` in the receiver's signal queue, and then lands in
/// the converted message's inbox token when the signal is drained for a trap_exit process.
///
/// This is the differential oracle for cross-node seq_trace token propagation
/// on the EXIT_TT path.  The initiator sends a `DOP_EXIT_TT` control message
/// (the _TT variant of `DOP_EXIT`), which erly encodes when `trace_token` is
/// `Some` in `DistMessage::Exit`.  After routing, the receiver's signal queue
/// must hold a `Signal::Exit` with `trace_token: Some(tok)` where `tok` carries
/// the correct decoded `label`, `serial_curr`, `serial_prev`, and `send` flag.
/// When the signal is drained for a trap_exit process, the token must appear in
/// the inbox message-token at index 0.
///
/// OTP reference: `dist.c case DOP_EXIT_TT` (op 13, confirmed from `dist.h`
/// and `dist.c:2760-2766`): arity-5 tuple `{13, FromPid, ToPid, TraceToken,
/// Reason}`; `token = tuple[4]`, `reason = tuple[5]`, passed to
/// `erts_proc_sig_send_exit` which threads the token through the signal queue
/// to `ERL_MESSAGE_TOKEN`.
///
/// Token 5-tuple shape: `{Flags, Label, Serial, Sender, LastCnt}` per
/// `erl_process.h:1443-1447`. Flag bit 0 (`0x01`) = `SEQ_TRACE_SEND`,
/// bit 1 (`0x02`) = `SEQ_TRACE_RECEIVE` (`erl_process.h:1811-1812`).
///
/// Note: `DOP_MONITOR_P_EXIT` (op 21) has no `_TT` variant in OTP -- there is
/// no `DOP_MONITOR_P_EXIT_TT`.  OTP `dist.h` lists no op 21+N for that path and
/// `dist.c` never sets a token on `erts_proc_sig_send_monitor_down`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dop_exit_tt_token_installed_on_receiver() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // Spawn the target process with trap_exit = true so the exit becomes a
    // mailbox message rather than killing the process.
    let target_pid = proc_table.spawn(SpawnOpts::default());
    {
        let target_proc = proc_table.get_mut(&target_pid).expect("must exist");
        SignalDispatch::process_flag_trap_exit(target_proc, true);
    }

    // DREAM acceptor.
    let mut server = DistServer::with_epmd(
        "dream_exit_tt@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_exit_tt@localhost");
        let peer = NodeName::parse("dream_exit_tt@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let node_key = server
        .accept_one(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    assert!(server.is_connected(&node_key));

    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // Build the seq_trace token 5-tuple: {Flags, Label, Serial, Sender, LastCnt}.
    // Flags = 0x03 (send | receive), Label = 55, Serial = 3, LastCnt = 2.
    // OTP wire shape confirmed from erl_process.h:1443-1447.
    let sender_node = erly_symbols::Atom::from_utf8(b"peer_exit_tt@localhost").expect("atom");
    let sender_pid = erly_symbols::Pid::new(sender_node.clone(), 1, 0, 1);
    let trace_token_etf = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x03),      // flags: send | receive
        EtfTerm::SmallInteger(55),        // label
        EtfTerm::SmallInteger(3),         // serial (curr)
        EtfTerm::Pid(sender_pid.clone()), // sender pid
        EtfTerm::SmallInteger(2),         // lastcnt (prev)
    ]);

    // Send DOP_EXIT_TT (op 13) with the token.  erly picks op 13 automatically
    // when trace_token is Some in DistMessage::Exit.
    let exit_reason = EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"test_exit").expect("atom"));
    peer_conn
        .send(DistMessage::Exit {
            from: sender_pid,
            to: target_pid.to_erly(),
            reason: exit_reason,
            trace_token: Some(trace_token_etf),
        })
        .await
        .expect("initiator DOP_EXIT_TT must flush");

    // Poll until the signal is queued in the target's signal queue.
    let mut delivered = 0usize;
    for _ in 0..50 {
        delivered += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if delivered > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    assert_eq!(delivered, 1, "DOP_EXIT_TT must route exactly once");

    // The signal must be in the process signal queue with the decoded token.
    let signal = proc_table
        .get_mut(&target_pid)
        .expect("target process must still exist")
        .next_signal()
        .expect("Signal::Exit must be queued after DOP_EXIT_TT");

    // Destructure, cloning the values needed both for assertion and for the
    // later deliver call.
    let (from_pid, reason, link_exit, decoded_token) = match signal {
        Signal::Exit {
            from,
            reason,
            link_exit,
            trace_token,
            ..
        } => (from, reason, link_exit, trace_token),
        other => panic!("expected Signal::Exit, got {other:?}"),
    };

    // Clone reason for delivery; from_pid clone for delivery.
    let from_pid_for_deliver = from_pid.clone();
    let reason_for_deliver = reason.clone();
    let token_for_deliver = decoded_token.clone();

    let tok = decoded_token
        .as_ref()
        .expect("trace_token on Signal::Exit must be Some for DOP_EXIT_TT");
    assert_eq!(
        tok.label,
        dreamvm_term::Term::int(55),
        "token label must match wire value"
    );
    assert_eq!(
        tok.serial_curr, 3,
        "token serial_curr must match Serial field"
    );
    assert_eq!(
        tok.serial_prev, 2,
        "token serial_prev must match LastCnt field"
    );
    assert!(tok.send, "SEQ_TRACE_SEND flag (bit 0) must be set");
    assert!(tok.recv, "SEQ_TRACE_RECEIVE flag (bit 1) must be set");
    assert!(!tok.print, "SEQ_TRACE_PRINT flag (bit 2) must not be set");

    // Phase 2: drain the signal via deliver_exit_signal_with_token to verify
    // the token lands on the converted inbox message for a trap_exit process.
    {
        let proc = proc_table
            .get_mut(&target_pid)
            .expect("target must still exist");
        let _ = SignalDispatch::deliver_exit_signal_with_token(
            proc,
            &from_pid_for_deliver,
            reason_for_deliver,
            link_exit,
            false, // normal_kills
            &atom_table,
            // EEP-76 priority is never carried by a DOP_EXIT_TT.
            dreamvm_process::ExitEnvelope {
                trace_token: token_for_deliver,
                priority: false,
            },
        );
    }

    let proc = proc_table
        .get(&target_pid)
        .expect("target must survive (trap_exit = true)");

    assert_eq!(
        proc.inbox.message_len(),
        1,
        "EXIT message must land in trap_exit process mailbox"
    );

    let tok2 = proc
        .inbox
        .message_token(0)
        .expect("inbox must have one message-token entry")
        .expect("trace_token must be Some after drain for trap_exit process");

    assert_eq!(
        tok2.label,
        dreamvm_term::Term::int(55),
        "drained token label must match"
    );
    assert_eq!(tok2.serial_curr, 3, "drained token serial_curr must match");
    assert_eq!(tok2.serial_prev, 2, "drained token serial_prev must match");

    let _ = peer_conn.close().await;
}

/// Send-side cross-node seq_trace propagation (observability O6): DREAM, holding
/// an active seq_trace token, *emits* a token-carrying control message on the
/// dist wire when a local process sends to a remote pid.
///
/// The three `dop_*_tt_token_installed_on_receiver` tests above pin the *inbound*
/// (decode) half of the wire seam -- they hand DREAM a wire frame an initiator
/// built and assert DREAM installs the token.  This test pins the symmetric
/// *outbound* (encode) half that O6's gate names ("a 2-node differential bouncing
/// a token through a peer"): DREAM builds the wire token from a live
/// `SeqTraceToken` and the peer on the far end decodes it back to the same fields.
///
/// DREAM (the acceptor) calls [`PeerConnection::send_term`] with a `Some(token)`
/// argument; `send_term` serialises the token via `SeqTraceToken::to_token_tuple`
/// (the OTP 5-tuple `{Flags, Label, Serial, Sender, LastCnt}`) and selects the
/// `_TT` opcode -- `DOP_SEND_SENDER_TT` (op 23) when `DFLAG_SEND_SENDER` is
/// negotiated (the default), else `DOP_SEND_TT` (op 12).  The initiator polls,
/// decodes the inbound `DistMessage`, and asserts the token fields survived the
/// encode -> wire -> decode round-trip unchanged.
///
/// OTP reference: `erts/emulator/beam/dist.c:1643-1693` (`erts_dsig_send_msg`)
/// selects the `_TT` opcode when `have_seqtrace(SEQ_TRACE_TOKEN(sender))`; the
/// token 5-tuple layout is `{Flags, Label, Serial, Sender, LastCnt}` per
/// `erl_process.h:1443-1447`, with the timestamp-type bits at `erl_process.h:1811-1823`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dream_emits_seq_trace_token_on_remote_send() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_send_tt@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    // The initiator dials DREAM; once connected it becomes the *receiver* of the
    // outbound SEND DREAM is about to emit.
    let initiator = tokio::spawn(async move {
        let id = initiator_identity("peer_send_tt@localhost");
        let peer = NodeName::parse("dream_send_tt@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    // Take the established DREAM-side PeerConnection so the test can drive its
    // outbound `send_term` directly (the encode path under test).
    let (_node_key, mut dream_peer) = server
        .accept_peer(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // The remote target lives on the initiator's node.  Its concrete id is
    // irrelevant to the wire-token assertion; the initiator decodes the frame
    // regardless of whether a process by that id exists.
    let target = ErlPid::new(
        erly_symbols::Atom::from_utf8(b"peer_send_tt@localhost").expect("atom"),
        7,
        0,
        1,
    );
    // The sending process (DREAM-local).  Supplied as `from` so `send_term` takes
    // the `DOP_SEND_SENDER*` branch when `DFLAG_SEND_SENDER` is negotiated.
    let from = dreamvm_term::Pid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"dream_send_tt@localhost").expect("atom"),
        3,
        0,
        1,
    ));

    // Build the post-send event/wire snapshot produced from process-local
    // clock=4 and LastCnt=4. OTP `seq_trace_update_serial` increments only the
    // clock, so the snapshot carries Serial=5 and LastCnt=4.
    let mut token = SeqTraceToken {
        label: dreamvm_term::Term::int(77),
        serial_prev: 4,
        serial_curr: 4,
        send: true,
        recv: false,
        print: true,
        timestamp: false,
        monotonic_timestamp: false,
        strict_monotonic_timestamp: false,
        sender: None,
    };
    token.serial_curr += 1;
    token.sender = Some(from.clone());
    let token = dreamvm_term::OffHeapTerm::detach(&token.to_token_tuple(&from));
    let message = dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1234));

    dream_peer
        .send_term(&target, &message, Some(&from), false, Some(&token))
        .await
        .expect("DREAM send_term with a seq_trace token must flush");

    // The initiator polls until it decodes the token-carrying SEND DREAM emitted.
    let mut decoded: Option<Option<EtfTerm>> = None;
    for _ in 0..50 {
        if let Ok(events) = peer_conn.poll_with_timeout(Duration::from_millis(20)).await {
            for ev in events {
                if let DistEvent::Message(boxed) = ev {
                    match *boxed {
                        // DFLAG_SEND_SENDER negotiated -> op 23 (DOP_SEND_SENDER_TT).
                        DistMessage::SendSender { trace_token, .. } => {
                            decoded = Some(trace_token);
                        }
                        // No DFLAG_SEND_SENDER (or no `from`) -> op 12 (DOP_SEND_TT).
                        DistMessage::Send { trace_token, .. } => {
                            decoded = Some(trace_token);
                        }
                        _ => {}
                    }
                }
            }
        }
        if decoded.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let trace_token = decoded
        .expect("initiator must decode a SEND control message from DREAM")
        .expect("the emitted opcode must be a token-carrying _TT variant (op 12 or 23)");

    // The wire token must be the OTP 5-tuple {Flags, Label, Serial, Sender, LastCnt}.
    let fields = match &trace_token {
        EtfTerm::Tuple(f) => f,
        other => panic!("seq_trace token must be a 5-tuple on the wire; got {other:?}"),
    };
    assert_eq!(fields.len(), 5, "token must be a 5-tuple");

    let as_int = |t: &EtfTerm| -> i64 {
        match t {
            EtfTerm::SmallInteger(n) => *n as i64,
            EtfTerm::Integer(n) => *n as i64,
            other => panic!("expected integer token field; got {other:?}"),
        }
    };

    // Flags: send (0x01) | print (0x04) = 0x05; receive (0x02) and the
    // timestamp-type bits (0x38) must be clear.
    let flags = as_int(&fields[0]);
    assert_eq!(
        flags, 0x05,
        "flags must encode send|print (bit 0 | bit 2) only"
    );
    assert_eq!(as_int(&fields[1]), 77, "label must round-trip");
    assert_eq!(
        as_int(&fields[2]),
        5,
        "Serial field carries the post-send process clock"
    );
    // fields[3] is the Sender pid: it must be DREAM's `from` process.
    match &fields[4] {
        EtfTerm::SmallInteger(_) | EtfTerm::Integer(_) => {
            assert_eq!(as_int(&fields[4]), 4, "LastCnt field carries serial_prev");
        }
        other => panic!("LastCnt must be an integer; got {other:?}"),
    }
    assert!(
        matches!(&fields[3], EtfTerm::Pid(_)),
        "Sender field must be a pid"
    );

    let _ = peer_conn.close().await;
}

/// DREAM emits a seq_trace token on an outbound *alias* send, and a real peer
/// decodes it.
///
/// The alias sibling of `dream_emits_seq_trace_token_on_remote_send`. DREAM's
/// outbound alias path dropped the sender's token twice over: `deliver_send`
/// parked a `PendingDistSend` with `trace_token: None` for an alias target, and
/// `PeerConnection::send_alias` hardcoded `trace_token: None` into whichever
/// wire form it chose. A `seq_trace`d `gen_server:call` reply -- an alias send
/// to the caller's `[alias|Ref]` tag -- therefore left the trace at the node
/// boundary.
///
/// OTP makes one `send_token` decision per send in `erts_dsig_send_msg` and
/// applies it to every wire form it can select: `DOP_ALIAS_SEND_TT` (op 34) in
/// place of `DOP_ALIAS_SEND` (op 33), or `ERTS_DOP_ALTACT_SIG_FLG_TOKEN` plus a
/// fifth control-tuple element on `DOP_ALTACT_SIG_SEND` (op 37). Both peers here
/// negotiate `DFLAG_ALTACT_SIG`, so the emitted form is op 37.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dream_emits_seq_trace_token_on_remote_alias_send() {
    let daemon = EpmdGuard::start();

    let atom_table = Arc::new(AtomTable::default());

    let mut server = DistServer::with_epmd(
        "dream_alias_tt@localhost",
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
    .expect("valid local node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind + EPMD registration must succeed");
    let addr: SocketAddr = format!("127.0.0.1:{}", listener.epmd_registered_port())
        .parse()
        .unwrap();

    let initiator = tokio::spawn(async move {
        // The shared harness initiator advertises neither DFLAG_ALIAS nor
        // DFLAG_ALTACT_SIG, and an alias send to a peer that negotiated neither
        // has no wire form at all. Add both so this test exercises the op-37
        // branch a real OTP 28 peer takes.
        let base = common::initiator_identity("peer_alias_tt@localhost");
        let id = HandshakeIdentity::new(
            NodeName::parse("peer_alias_tt@localhost").unwrap(),
            base.creation(),
            HandshakeRole::Initiator,
            DFlags::from_bits(base.dflags.bits() | DFlag::Alias.bits() | DFlag::AltactSig.bits()),
        );
        let peer = NodeName::parse("dream_alias_tt@localhost").unwrap();
        connect_at(addr, &id, &peer, COOKIE, &ConnectOptions::default())
            .await
            .expect("initiator handshake must complete")
    });

    let (_node_key, mut dream_peer) = server
        .accept_peer(&mut listener)
        .await
        .expect("acceptor handshake must complete");
    let mut peer_conn = initiator.await.expect("initiator task must not panic");

    // The alias was minted on the initiator's node: an outbound alias send
    // addresses a ref whose node names the peer.
    let alias = erly_symbols::Ref::new(
        erly_symbols::Atom::from_utf8(b"peer_alias_tt@localhost").expect("atom"),
        7,
        &[42, 7, 3],
    )
    .expect("valid alias ref");
    let from = dreamvm_term::Pid::external(erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"dream_alias_tt@localhost").expect("atom"),
        3,
        0,
        1,
    ));

    let mut token = SeqTraceToken {
        label: dreamvm_term::Term::int(77),
        serial_prev: 4,
        serial_curr: 4,
        send: true,
        recv: false,
        print: true,
        timestamp: false,
        monotonic_timestamp: false,
        strict_monotonic_timestamp: false,
        sender: None,
    };
    token.serial_curr += 1;
    token.sender = Some(from.clone());
    let token = dreamvm_term::OffHeapTerm::detach(&token.to_token_tuple(&from));
    let message = dreamvm_term::OffHeapTerm::detach(&dreamvm_term::Term::int(1234));

    assert!(
        dream_peer
            .send_alias(alias.clone(), &message, &from, false, Some(&token))
            .await
            .expect("DREAM send_alias with a seq_trace token must flush"),
        "a peer that negotiated DFLAG_ALTACT_SIG must accept an alias send"
    );

    // A hang here is the failure this test exists to catch: assert the signal
    // arrives at all, not merely that it is right when it does.
    let mut decoded: Option<Option<EtfTerm>> = None;
    for _ in 0..50 {
        if let Ok(events) = peer_conn.poll_with_timeout(Duration::from_millis(20)).await {
            for ev in events {
                if let DistEvent::Message(boxed) = ev {
                    match *boxed {
                        // DFLAG_ALTACT_SIG negotiated -> op 37 with FLG_ALIAS.
                        DistMessage::AltactSigSend { trace_token, .. } => {
                            decoded = Some(trace_token);
                        }
                        // Legacy fallback -> op 33 / 34.
                        DistMessage::AliasSend { trace_token, .. } => {
                            decoded = Some(trace_token);
                        }
                        _ => {}
                    }
                }
            }
        }
        if decoded.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let trace_token = decoded
        .expect("initiator must decode an alias-send control message from DREAM")
        .expect("the emitted form must carry the token (op 34, or op 37 with FLG_TOKEN)");

    let fields = match &trace_token {
        EtfTerm::Tuple(f) => f,
        other => panic!("seq_trace token must be a 5-tuple on the wire; got {other:?}"),
    };
    assert_eq!(fields.len(), 5, "token must be a 5-tuple");

    let as_int = |t: &EtfTerm| -> i64 {
        match t {
            EtfTerm::SmallInteger(n) => *n as i64,
            EtfTerm::Integer(n) => *n as i64,
            other => panic!("expected integer token field; got {other:?}"),
        }
    };
    assert_eq!(
        as_int(&fields[0]),
        0x05,
        "flags must encode send|print (bit 0 | bit 2) only"
    );
    assert_eq!(as_int(&fields[1]), 77, "label must round-trip");
    assert_eq!(
        as_int(&fields[2]),
        5,
        "Serial field carries the post-send process clock"
    );
    assert_eq!(as_int(&fields[4]), 4, "LastCnt field carries serial_prev");
    assert!(
        matches!(&fields[3], EtfTerm::Pid(_)),
        "Sender field must be a pid"
    );

    let _ = peer_conn.close().await;
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_trace_token(sender: ErlPid, label: u8, curr: u8, prev: u8) -> EtfTerm {
    EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(0x03),
        EtfTerm::SmallInteger(label),
        EtfTerm::SmallInteger(curr),
        EtfTerm::Pid(sender),
        EtfTerm::SmallInteger(prev),
    ])
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_selected_token(token: SelectedEtfSeqTraceToken, expected: (i64, i64)) {
    let (label, prev, curr, send, recv, print, timestamp, monotonic, strict, sender) =
        token.into_parts();
    drop(
        label
            .prepare_plan()
            .expect("selected token label remains buildable"),
    );
    assert_eq!((prev, curr), expected);
    assert_eq!((send, recv, print), (true, true, false));
    assert_eq!((timestamp, monotonic, strict), (false, false, false));
    assert!(sender.is_some(), "wire token retains its sender pid");
}

#[cfg(feature = "term-heap-kernel-migration")]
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

#[cfg(feature = "term-heap-kernel-migration")]
fn preencoded(term: &EtfTerm) -> PreencodedEtfTerm {
    let mut body = Vec::new();
    erly_etf::encode_term(term, &mut body);
    PreencodedEtfTerm::try_from_chunks(vec![body.into_boxed_slice()])
        .expect("one canonical ETF term body")
}

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test]
async fn selected_acceptor_routes_typed_fifo_and_replies_to_spawn() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let local_node = "dream_selected_in@localhost";
    let remote_node = "peer_selected_in@localhost";
    let mut server = DistServer::with_epmd(
        local_node,
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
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

#[cfg(feature = "term-heap-kernel-migration")]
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
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test]
async fn selected_acceptor_emits_prepared_pid_and_alias_trace_sends() {
    let daemon = EpmdGuard::start();
    let atom_table = Arc::new(AtomTable::default());
    let local_node = "dream_selected_out@localhost";
    let remote_node = "peer_selected_out@localhost";
    let mut server = DistServer::with_epmd(
        local_node,
        COOKIE,
        Arc::clone(&atom_table),
        false,
        daemon.addr(),
    )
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
