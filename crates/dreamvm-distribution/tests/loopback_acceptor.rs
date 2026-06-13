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
//! `router::route_message` inbound path that outbound-initiated peers use.
//!
//! This is the analogue of `live_node.rs`: instead of DREAM dialing OTP, an
//! initiator dials DREAM. Both ends are in-process; since v0.5 C2 the acceptor's
//! `bind` registers with EPMD, so a private `epmd` (from the pinned OTP) is
//! started in-test. The initiator still dials the acceptor directly via
//! `connect_at` (no EPMD lookup). The test self-skips when `epmd` is absent on
//! PATH, matching the crate's headless convention.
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
use dreamvm_process::{ProcessTable, SeqTraceToken, Signal, SignalDispatch, SpawnOpts};
use erly_erldist_tokio::{AsyncAdapter, ConnectOptions, DistEvent, DistMessage, connect_at};
use erly_etf::Term as EtfTerm;
use erly_symbols::{NodeName, Pid as ErlPid, Ref as ErlRef};

use common::{EpmdGuard, epmd_available, initiator_identity};
use dreamvm_test_epmd as common;

const COOKIE: &str = "loopbackcookie";

// Since v0.5 C2, `DistServer::bind` registers with EPMD (the public erly
// `bind`), so even an otherwise-local acceptor needs a daemon to bind. The
// shared `common` harness runs a private `epmd` on an ephemeral port; the
// initiator still dials the acceptor directly via `connect_at` (no EPMD
// lookup), so the handshake + SEND routing assertions are unchanged from C1.
// The tests self-skip when `epmd` is absent on PATH (headless convention).

/// Full loopback: DREAM accepts an inbound handshake, then routes a SEND.
#[tokio::test]
async fn dream_accepts_inbound_handshake_and_routes_send() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping loopback acceptor test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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
            to: target_pid.clone(),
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
        proc.mailbox.len(),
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
/// the receiver's `mailbox_tokens` entry for that message must be `Some(token)`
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
#[tokio::test]
async fn dop_send_sender_tt_token_installed_on_receiver() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping DOP_SEND_SENDER_TT token test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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
            to: target_pid.clone(),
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

    assert_eq!(proc.mailbox.len(), 1, "message must land in mailbox");

    // The mailbox_tokens entry for the first message must be Some with the
    // decoded token values from the wire.
    let tok = proc
        .mailbox_tokens
        .front()
        .expect("mailbox_tokens must have one entry")
        .as_ref()
        .expect("trace_token for DOP_SEND_SENDER_TT must be Some");

    assert_eq!(tok.label, 42, "token label must match wire value");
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
/// routing, the receiver's `mailbox_tokens` entry for that message must be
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
#[tokio::test]
async fn dop_reg_send_tt_token_installed_on_receiver() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping DOP_REG_SEND_TT token test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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

    assert_eq!(proc.mailbox.len(), 1, "message must land in mailbox");

    // The mailbox_tokens entry for the first message must be Some with the
    // decoded token values from the wire.
    let tok = proc
        .mailbox_tokens
        .front()
        .expect("mailbox_tokens must have one entry")
        .as_ref()
        .expect("trace_token for DOP_REG_SEND_TT must be Some");

    assert_eq!(tok.label, 99, "token label must match wire value");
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
#[tokio::test]
async fn spawn_request_round_trip() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping spawn round-trip test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // A local process that represents the "requesting process" on the initiator
    // side -- the one that would receive the {spawn_reply, Ref, ok, Pid} message
    // in the real flow.
    let requester_pid = proc_table.spawn(SpawnOpts::default());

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
    let request_ref = ErlRef::new(
        erly_symbols::Atom::from_utf8(b"peer_spawn@localhost").expect("static"),
        0,
        &[1, 0, 0],
    )
    .expect("valid ref");

    peer_conn
        .send(DistMessage::SpawnRequest {
            request_id: request_ref.clone(),
            from: requester_pid.clone(),
            group_leader: requester_pid.clone(),
            module: module_atom,
            function: function_atom,
            arity: 0,
            arg_list: EtfTerm::Nil,
            options: vec![],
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
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping bad-cookie acceptor test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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
/// `mailbox_tokens` when the signal is drained for a trap_exit process.
///
/// This is the differential oracle for cross-node seq_trace token propagation
/// on the EXIT_TT path.  The initiator sends a `DOP_EXIT_TT` control message
/// (the _TT variant of `DOP_EXIT`), which erly encodes when `trace_token` is
/// `Some` in `DistMessage::Exit`.  After routing, the receiver's signal queue
/// must hold a `Signal::Exit` with `trace_token: Some(tok)` where `tok` carries
/// the correct decoded `label`, `serial_curr`, `serial_prev`, and `send` flag.
/// When the signal is drained for a trap_exit process, the token must appear in
/// `mailbox_tokens[0]`.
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
#[tokio::test]
async fn dop_exit_tt_token_installed_on_receiver() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping DOP_EXIT_TT token test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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
            to: target_pid.clone(),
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
    assert_eq!(tok.label, 55, "token label must match wire value");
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
    // the token lands in mailbox_tokens for a trap_exit process.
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
            token_for_deliver,
        );
    }

    let proc = proc_table
        .get(&target_pid)
        .expect("target must survive (trap_exit = true)");

    assert_eq!(
        proc.mailbox.len(),
        1,
        "EXIT message must land in trap_exit process mailbox"
    );

    let tok2 = proc
        .mailbox_tokens
        .front()
        .expect("mailbox_tokens must have one entry")
        .as_ref()
        .expect("trace_token must be Some after drain for trap_exit process");

    assert_eq!(tok2.label, 55, "drained token label must match");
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
/// argument; `send_term` serialises the token via `SeqTraceToken::to_dist_term`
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
#[tokio::test]
async fn dream_emits_seq_trace_token_on_remote_send() {
    if !epmd_available() {
        eprintln!("hint: `epmd` not on PATH; skipping send-side seq_trace token test");
        return;
    }
    let daemon = match EpmdGuard::start_on_free_port() {
        Some(d) => d,
        None => {
            eprintln!("hint: could not start epmd on a free port; skipping");
            return;
        }
    };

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
    let from = dreamvm_term::Pid::new(erly_symbols::Pid::new(
        erly_symbols::Atom::from_utf8(b"dream_send_tt@localhost").expect("atom"),
        3,
        0,
        1,
    ));

    // Build the sender's live token and advance the serial exactly as the
    // `deliver_send` path does before a remote send (OTP `seq_trace_update_serial`).
    // Start at serial_curr = 4; after `update_serial_for_send` the wire token
    // carries serial_curr = 5 (current) and serial_prev = 4 (lastcnt).
    let mut token = SeqTraceToken {
        label: 77,
        serial_prev: 0,
        serial_curr: 4,
        send: true,
        recv: false,
        print: true,
        timestamp: false,
        monotonic_timestamp: false,
        strict_monotonic_timestamp: false,
        sender: None,
    };
    token.update_serial_for_send(&from);

    dream_peer
        .send_term(
            &target,
            &dreamvm_term::Term::int(1234),
            Some(&from),
            None, // local_id: non-registered local node -> nonode@nohost shapes (fine for this assertion)
            &atom_table,
            Some(&token),
        )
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
        "Serial field carries serial_curr (post update_serial_for_send)"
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
