//! DREAM-to-OTP distribution differential.
//!
//! # What this covers
//!
//! Most integration tests in this crate use an erly initiator or acceptor as
//! the peer. This test instead starts an OTP `erl -name` node against a private
//! OTP `epmd` and drives the Erlang distribution protocol between DREAM and
//! OTP:
//!
//! - **Handshake** (`recv_name` / `recv_status` / `recv_challenge` /
//!   `send_challenge_reply` / `recv_challenge_ack`): DREAM dials the real node;
//!   the C BEAM emitter sends the challenge and validates DREAM's reply digest
//!   with `gen_digest` (`dist_util.erl:546`). A completed handshake proves
//!   DREAM's DFLAGS set is accepted by the reference OTP node and its reply
//!   digest matches C BEAM's expectation byte-for-byte.
//!
//! - **ETF-over-dist round-trip + pid encoding**: DREAM sends a `DOP_REG_SEND`
//!   to a registered `echo` process on the C node, carrying DREAM's own pid as
//!   the reply address inside the payload. The C node decodes that pid
//!   (`NEW_PID_EXT` with DREAM's node atom + creation), sends a reply *back*
//!   addressed to it, and DREAM decodes the inbound `DOP_SEND`. A successful
//!   round-trip proves the pid DREAM minted is wire-decodable by C BEAM, routable
//!   back, and that DREAM decodes C BEAM's reply ETF.
//!
//! # Toolchain
//!
//! Discovery follows `DREAM_OTP_ROOT`, then `erl` on `PATH`. The tests skip
//! when that installation does not also contain `epmd`; release preflight
//! supplies and verifies the workspace-pinned version.
//!
//! # OTP reference
//!
//! Handshake: `lib/kernel/src/dist_util.erl` (`handshake_we_started/1`).
//! REG_SEND: `erts/emulator/beam/dist.c` `erts_dsig_send_msg`
//! (`{DOP_REG_SEND, From, Cookie, ToName}` + payload, op 6).
//! Pid encoding: `erts/emulator/beam/external.c` `enc_pid` (`NEW_PID_EXT`).

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use dreamvm_atom_table::AtomTable;
use dreamvm_distribution::DistClient;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Term;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use dreamvm_test_toolchain::free_port;
use erly_erldist::DFlag;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_erldist::{PreencodedEtfTerm, PreparedDistSend, PreparedDistSendTarget};
use erly_erldist_tokio::{DistEvent, DistMessage};
use erly_etf::Term as EtfTerm;
use erly_symbols::Pid as ErlPid;

const COOKIE: &str = "dreamcbeamcookie";

/// The selected OTP root, or `None` when either required tool is absent.
fn reference_otp_root() -> Option<PathBuf> {
    let installation = dreamvm_test_toolchain::OtpInstallation::discover().ok()?;
    installation.executable("erl").ok()?;
    installation.executable("epmd").ok()?;
    Some(installation.root().to_path_buf())
}

/// A private `epmd` from the reference OTP installation. Killed on drop.
struct EpmdProc {
    epmd: Child,
}

impl EpmdProc {
    /// Boot a real `epmd` on `epmd_port`.
    fn start(otp_root: &Path, epmd_port: u16) -> std::io::Result<Self> {
        let epmd = Command::new(otp_root.join("bin/epmd"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .arg("-port")
            .arg(epmd_port.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        // Give epmd a moment to bind before any node registers.
        std::thread::sleep(Duration::from_millis(300));
        Ok(Self { epmd })
    }
}

impl Drop for EpmdProc {
    fn drop(&mut self) {
        let _ = self.epmd.kill();
        let _ = self.epmd.wait();
    }
}

/// An `erl -name` node from the reference OTP installation. Killed on drop.
struct ErlNode {
    node: Child,
}

impl ErlNode {
    /// Boot a real `erl` node registered against the epmd on `epmd_port`,
    /// running `eval` after start. Returns only after `ready_marker` appears on
    /// stdout, so callers never race the node's `-eval` setup.
    fn start(
        otp_root: &Path,
        epmd_port: u16,
        node_name: &str,
        eval: &str,
        ready_marker: &str,
        ready_timeout: Duration,
    ) -> std::io::Result<Self> {
        let mut node = Command::new(otp_root.join("bin/erl"))
            .env("ERL_EPMD_PORT", epmd_port.to_string())
            .args([
                "-name",
                node_name,
                "-setcookie",
                COOKIE,
                "-noinput",
                "-noshell",
                "-eval",
                eval,
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;

        let stdout = node.stdout.take().expect("piped C-BEAM stdout");
        let marker = ready_marker.to_owned();
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel(1);
        let reader = std::thread::spawn(move || {
            let ready = BufReader::new(stdout)
                .lines()
                .find_map(|line| match line {
                    Ok(line) if line.contains(&marker) => Some(Ok(())),
                    Ok(_) => None,
                    Err(error) => Some(Err(error)),
                })
                .unwrap_or_else(|| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "C-BEAM exited before its readiness marker",
                    ))
                });
            let _ = ready_tx.send(ready);
        });

        let ready = ready_rx.recv_timeout(ready_timeout).map_err(|error| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("C-BEAM did not print {ready_marker:?}: {error}"),
            )
        });
        let ready = match ready {
            Ok(ready) => ready,
            Err(error) => {
                let _ = node.kill();
                let _ = node.wait();
                let _ = reader.join();
                return Err(error);
            }
        };
        reader
            .join()
            .map_err(|_| std::io::Error::other("C-BEAM readiness reader thread panicked"))?;
        if let Err(error) = ready {
            let _ = node.kill();
            let _ = node.wait();
            return Err(error);
        }
        Ok(Self { node })
    }
}

impl Drop for ErlNode {
    fn drop(&mut self) {
        let _ = self.node.kill();
        let _ = self.node.wait();
    }
}

/// The echo server loop, registered as `echo`. Two clauses:
/// - `{From, Msg}`        -> `From ! {echo, Msg, node()}` (the basic echo).
/// - `{From, whoami, Tag}` -> `From ! {whoami, Tag, self()}` (hands DREAM the
///   echo process's *own* C-BEAM pid so DREAM can bounce a C-BEAM-minted pid
///   back -- the reverse of the DREAM-pid encode check).
const ECHO_EVAL: &str = "register(echo, spawn(fun Loop() -> \
     receive \
       {From, whoami, Tag} -> From ! {whoami, Tag, self()}, Loop() ; \
       {From, deliver, P, Tag} -> P ! {delivered, Tag}, Loop() ; \
       {From, Msg} -> From ! {echo, Msg, node()}, Loop() ; \
       _ -> Loop() end end)), \
     io:format(\"DREAM_PEER_READY~n\", []).";

/// DREAM dials a real C-BEAM node, completes the handshake, and round-trips a
/// message through a registered `echo` process.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn dream_connects_to_real_cbeam_and_round_trips() {
    let Some(otp_root) = reference_otp_root() else {
        eprintln!("cbeam_peer: reference OTP `erl` or `epmd` is unavailable; skipping");
        return;
    };

    let epmd_port = free_port();
    let peer_node = "dream_cbeam_peer@127.0.0.1";
    let _epmd = EpmdProc::start(&otp_root, epmd_port)
        .expect("the reference OTP epmd must start when the toolchain is present");
    let _peer = ErlNode::start(
        &otp_root,
        epmd_port,
        peer_node,
        ECHO_EVAL,
        "DREAM_PEER_READY",
        Duration::from_secs(20),
    )
    .expect("the reference OTP echo node must reach its readiness marker");

    let atom_table = Arc::new(AtomTable::default());

    // DREAM dials the real node. The EPMD address points at the private C epmd
    // the peer registered with, so DREAM's `port_please` resolves the node's
    // real dist port.
    let epmd_addr = SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let local_node = "dream_cbeam_local@127.0.0.1";
    let client = DistClient::with_epmd(local_node, COOKIE, Arc::clone(&atom_table), epmd_addr)
        .expect("local node name parses");

    // Handshake: DREAM -> OTP.
    //
    // `connect_peer` performs the EPMD lookup + full initiator handshake against
    // the reference OTP node and hands back the live connection. An OTP node
    // accepts only one connection per remote node name, so we dial exactly once
    // and drive the round-trip on this `PeerConnection`.
    let mut peer = client
        .connect_peer(&erly_symbols::NodeName::parse(peer_node).unwrap())
        .await
        .unwrap_or_else(|e| panic!("DREAM handshake to the real C-BEAM node must complete: {e}"));

    // Diagnostic: the negotiated DFLAGS (the AND of DREAM's advertised set and
    // the reference OTP node's). The atom-cache and fragmentation checks below
    // are only a meaningful differential if these bits survived negotiation.
    let flags = peer.negotiated_flags;
    eprintln!(
        "cbeam_peer: negotiated flags atom_cache={} fragments={} big_creation={} \
         v4_nc={} send_sender={} handshake23={} peer_creation={}",
        flags.contains(DFlag::DistHdrAtomCache),
        flags.contains(DFlag::Fragments),
        flags.contains(DFlag::BigCreation),
        flags.contains(DFlag::V4Nc),
        flags.contains(DFlag::SendSender),
        flags.contains(DFlag::Handshake23),
        peer.peer_creation,
    );
    assert!(
        flags.contains(DFlag::DistHdrAtomCache),
        "the reference OTP node must negotiate DFLAG_DIST_HDR_ATOM_CACHE with DREAM"
    );
    assert!(
        flags.contains(DFlag::Fragments),
        "the reference OTP node must negotiate DFLAG_FRAGMENTS with DREAM"
    );
    assert!(
        peer.peer_creation != 0,
        "the real node's EPMD-assigned creation must be non-zero on the wire"
    );

    // DREAM's reply pid: a locally-minted pid carrying DREAM's local node atom.
    // The C node decodes this pid from the payload and sends its reply back to
    // it -- exercising NEW_PID_EXT encode (DREAM) -> decode (C BEAM) -> route.
    let reply_pid = ErlPid::new(
        erly_symbols::Atom::from_utf8(local_node.as_bytes()).expect("node atom"),
        1,
        0,
        1,
    );
    let from = dreamvm_term::Pid::external(reply_pid.clone());

    // === Round-trip 1: small message, pid + atom payload ===
    //
    // {ReplyPid, dream_ping} -> echo replies {echo, dream_ping, node()}. Proves
    // the handshake carried a usable channel, DREAM's pid is wire-decodable by C
    // BEAM and routable back, and DREAM decodes C BEAM's reply ETF.
    let reply = echo_round_trip(
        &mut peer,
        &from,
        &reply_pid,
        Term::atom(erly_symbols::Atom::from_utf8(b"dream_ping").expect("atom")),
        &atom_table,
    )
    .await
    .expect("DREAM must receive the echo reply from the real C-BEAM node");
    assert_echo_reply(&reply, "dream_ping", peer_node);

    // === Round-trip 1b: bounce a C-BEAM-minted pid back to C BEAM ===
    //
    // Round-trip 1 proved DREAM's pid is decodable by C BEAM. This proves the
    // reverse: DREAM decodes a *C-BEAM-minted* pid (the echo proc's `self()`,
    // carrying the C node's real EPMD creation in NEW_PID_EXT), then re-encodes
    // it on an outbound send and C BEAM routes a message to it. A pid that
    // survives decode -> re-encode with the wrong creation would not route.
    //
    // Step 1: ask the echo proc for its own pid via `{From, whoami, Tag}`.
    let whoami_payload = Term::tuple(vec![
        Term::pid(dreamvm_term::Pid::external(reply_pid.clone())),
        Term::atom(erly_symbols::Atom::from_utf8(b"whoami").expect("atom")),
        Term::int(7),
    ]);
    let whoami_payload = dreamvm_term::OffHeapTerm::detach(&whoami_payload);
    peer.send_reg("echo", &from, &whoami_payload, false, None)
        .await
        .expect("whoami REG_SEND must flush");
    let whoami_reply = poll_reply(&mut peer)
        .await
        .expect("DREAM must receive the {whoami, Tag, EchoPid} reply");
    let EtfTerm::Tuple(wf) = &whoami_reply else {
        panic!("whoami reply must be a tuple; got {whoami_reply:?}");
    };
    assert!(
        matches!(&wf[0], EtfTerm::Atom(a) if a.as_str() == "whoami"),
        "whoami reply tag must be `whoami`; got {:?}",
        wf[0]
    );
    let echo_pid = match &wf[2] {
        EtfTerm::Pid(p) => p.clone(),
        other => panic!("whoami reply field 2 must be the echo proc's C-BEAM pid; got {other:?}"),
    };
    assert_eq!(
        echo_pid.node().as_str(),
        peer_node,
        "the C-BEAM pid must carry the C node's node atom"
    );
    assert_ne!(
        echo_pid.creation(),
        0,
        "the C-BEAM pid must carry the C node's non-zero EPMD creation"
    );

    // Step 2: hand the C node a pid as a *payload value* (`{From, deliver, P,
    // Tag}`) and have it route `{delivered, Tag}` to `P`. We pass `reply_pid`
    // (DREAM-side) as `P` so the confirmation is observable on DREAM. This proves
    // DREAM encodes a pid embedded in a nested payload position (not just the
    // control-message `From`) such that C BEAM decodes and routes to it. The
    // `echo_pid` creation assertions above already proved DREAM decoded the
    // C-BEAM-minted pid with its real creation.
    let deliver_payload = Term::tuple(vec![
        Term::pid(dreamvm_term::Pid::external(reply_pid.clone())),
        Term::atom(erly_symbols::Atom::from_utf8(b"deliver").expect("atom")),
        Term::pid(dreamvm_term::Pid::external(reply_pid.clone())),
        Term::int(99),
    ]);
    let deliver_payload = dreamvm_term::OffHeapTerm::detach(&deliver_payload);
    peer.send_reg("echo", &from, &deliver_payload, false, None)
        .await
        .expect("deliver REG_SEND must flush");
    let delivered = poll_reply(&mut peer)
        .await
        .expect("DREAM must receive the {delivered, Tag} confirmation routed via a pid payload");
    let EtfTerm::Tuple(df) = &delivered else {
        panic!("delivered reply must be a tuple; got {delivered:?}");
    };
    assert!(
        matches!(&df[0], EtfTerm::Atom(a) if a.as_str() == "delivered"),
        "delivered tag must be `delivered`; got {:?}",
        df[0]
    );
    assert!(
        matches!(&df[1], EtfTerm::SmallInteger(99) | EtfTerm::Integer(99)),
        "delivered tag value must round-trip 99; got {:?}",
        df[1]
    );

    // === Round-trip 2-4: atom-cache reuse (DFLAG_DIST_HDR_ATOM_CACHE) ===
    //
    // The first send seeds the per-connection atom cache (echo, the node atom,
    // the message atom); subsequent sends reusing those atoms ride the cache as
    // index references rather than re-sending the atom text. The differential:
    // DREAM's cache-encoded dist header must be decodable by the real C node and
    // the C node's cache-encoded replies decodable by DREAM. We send the SAME
    // atom three more times -- each reply must round-trip identically, which only
    // holds if DREAM's atom-cache header interops byte-compatibly with C BEAM.
    for round in 0..3 {
        let reply = echo_round_trip(
            &mut peer,
            &from,
            &reply_pid,
            Term::atom(erly_symbols::Atom::from_utf8(b"cached_atom").expect("atom")),
            &atom_table,
        )
        .await
        .unwrap_or_else(|| panic!("atom-cache round {round}: no echo reply from C BEAM"));
        assert_echo_reply(&reply, "cached_atom", peer_node);
    }

    // === Round-trip 5: large message -> fragmentation (DFLAG_FRAGMENTS) ===
    //
    // A payload whose encoded size exceeds erly's 64 KiB fragment threshold is
    // split into DIST_FRAG_HEADER + DIST_FRAG_CONT frames on send; the C node
    // must reassemble it, echo it back (itself fragmented), and DREAM must
    // reassemble the inbound fragments. A 256 KiB binary clears the threshold
    // comfortably (>= 4 fragments each way).
    let big = vec![0xABu8; 256 * 1024];
    let reply = echo_round_trip(
        &mut peer,
        &from,
        &reply_pid,
        Term::binary(big.clone()),
        &atom_table,
    )
    .await
    .expect("DREAM must receive the fragmented echo reply from C BEAM");
    // field 1 must be the 256 KiB binary, byte-identical after the
    // fragment -> reassemble -> echo -> fragment -> reassemble round-trip.
    let EtfTerm::Tuple(fields) = &reply else {
        panic!("fragmented echo reply must be a 3-tuple; got a non-tuple");
    };
    match &fields[1] {
        EtfTerm::Binary(b) => {
            assert_eq!(
                b.len(),
                big.len(),
                "fragmented binary must round-trip its full length"
            );
            assert!(
                b.iter().all(|&byte| byte == 0xAB),
                "fragmented binary bytes must survive reassembly intact"
            );
        }
        other => panic!("fragmented reply field 1 must be a Binary; got {other:?}"),
    }

    drop(peer);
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
            .expect("selected C-BEAM frame flushes one bounded segment");
    }
    assert!(
        !peer.has_pending_selected_prepared_write(),
        "selected C-BEAM prepared frame must drain"
    );
}

/// The selected transport reaches the same real registered C-BEAM process
/// through the prepared RegName FIFO, without rebuilding a raw DREAM term.
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test]
async fn dream_connects_to_real_cbeam_and_round_trips() {
    let Some(otp_root) = reference_otp_root() else {
        eprintln!("cbeam_peer: reference OTP `erl` or `epmd` is unavailable; skipping");
        return;
    };

    let epmd_port = free_port();
    let peer_node = "dream_cbeam_peer@127.0.0.1";
    let _epmd = EpmdProc::start(&otp_root, epmd_port)
        .expect("the reference OTP epmd must start when the toolchain is present");
    let _peer = ErlNode::start(
        &otp_root,
        epmd_port,
        peer_node,
        ECHO_EVAL,
        "DREAM_PEER_READY",
        Duration::from_secs(20),
    )
    .expect("the reference OTP echo node must reach its readiness marker");

    let atom_table = Arc::new(AtomTable::default());
    let local_node = "dream_cbeam_local@127.0.0.1";
    let client = DistClient::with_epmd(
        local_node,
        COOKIE,
        atom_table,
        SocketAddr::from(([127, 0, 0, 1], epmd_port)),
    )
    .expect("local node name parses");
    let mut peer = client
        .connect_peer(&erly_symbols::NodeName::parse(peer_node).unwrap())
        .await
        .unwrap_or_else(|error| {
            panic!("DREAM handshake to the real C-BEAM node must complete: {error}")
        });

    assert!(peer.negotiated_flags.contains(DFlag::DistHdrAtomCache));
    assert!(peer.negotiated_flags.contains(DFlag::Fragments));
    let reply_pid = ErlPid::new(
        erly_symbols::Atom::from_utf8(local_node.as_bytes()).expect("node atom"),
        1,
        0,
        1,
    );

    for message in [
        EtfTerm::Atom(erly_symbols::Atom::from_utf8(b"dream_ping").expect("message atom")),
        EtfTerm::Binary(vec![0xAB; 256 * 1024]),
    ] {
        let payload = EtfTerm::Tuple(vec![EtfTerm::Pid(reply_pid.clone()), message.clone()]);
        let frame = peer
            .prepare_selected_preencoded_send(PreparedDistSend::new(
                reply_pid.clone(),
                PreparedDistSendTarget::RegName {
                    name: erly_symbols::Atom::from_utf8(b"echo").expect("registered name atom"),
                    priority: false,
                },
                None,
                preencoded(&payload),
            ))
            .expect("prepare selected registered send");
        peer.commit_selected_prepared_send(frame, None, || Ok::<_, core::convert::Infallible>(()))
            .expect("commit selected registered send");
        flush_selected_frame(&mut peer);

        let reply = poll_reply(&mut peer)
            .await
            .expect("the real C-BEAM echo process must reply");
        let EtfTerm::Tuple(ref fields) = reply else {
            panic!("echo reply must be a tuple")
        };
        assert!(matches!(&fields[0], EtfTerm::Atom(atom) if atom.as_str() == "echo"));
        assert_eq!(fields[1], message);
        assert!(matches!(&fields[2], EtfTerm::Atom(atom) if atom.as_str() == peer_node));
    }
}

/// Send `{ReplyPid, Msg}` to the `echo` process and wait for the reply
/// `{echo, Msg, node()}` addressed back to `reply_pid`. Returns the decoded
/// reply ETF term, or `None` if no reply arrived within the poll budget.
#[cfg(not(feature = "term-heap-kernel-migration"))]
async fn echo_round_trip(
    peer: &mut dreamvm_distribution::PeerConnection,
    from: &dreamvm_term::Pid,
    reply_pid: &ErlPid,
    msg: Term,
    _atom_table: &Arc<AtomTable>,
) -> Option<EtfTerm> {
    let payload = Term::tuple(vec![
        Term::pid(dreamvm_term::Pid::external(reply_pid.clone())),
        msg,
    ]);
    let payload = dreamvm_term::OffHeapTerm::detach(&payload);
    peer.send_reg("echo", from, &payload, false, None)
        .await
        .expect("REG_SEND to the C-BEAM echo process must flush");
    poll_reply(peer).await
}

/// Poll the connection for the next inbound `DOP_SEND` / `DOP_SEND_SENDER`
/// message term (any shape), or `None` within the poll budget.
async fn poll_reply(peer: &mut dreamvm_distribution::PeerConnection) -> Option<EtfTerm> {
    for _ in 0..150 {
        let events = peer
            .poll_events(Duration::from_millis(50))
            .await
            .expect("poll must not error");
        for ev in events {
            if let DistEvent::Message(boxed) = ev {
                match *boxed {
                    DistMessage::Send { message, .. } | DistMessage::SendSender { message, .. } => {
                        return Some(message);
                    }
                    _ => {}
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

/// Assert an echo reply is `{echo, <expected_atom>, <peer_node>}`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assert_echo_reply(reply: &EtfTerm, expected_atom: &str, peer_node: &str) {
    let EtfTerm::Tuple(fields) = reply else {
        panic!("echo reply must be a 3-tuple; got {reply:?}");
    };
    assert_eq!(fields.len(), 3, "echo reply must be a 3-tuple: {reply:?}");
    assert!(
        matches!(&fields[0], EtfTerm::Atom(a) if a.as_str() == "echo"),
        "field 0 must be the atom `echo`; got {:?}",
        fields[0]
    );
    assert!(
        matches!(&fields[1], EtfTerm::Atom(a) if a.as_str() == expected_atom),
        "field 1 must round-trip the sent atom `{expected_atom}`; got {:?}",
        fields[1]
    );
    assert!(
        matches!(&fields[2], EtfTerm::Atom(a) if a.as_str() == peer_node),
        "field 2 must be the C-BEAM peer's node atom; got {:?}",
        fields[2]
    );
}

/// Reverse direction: a real C-BEAM node *initiates* the connection to DREAM's
/// acceptor (`net_adm:ping` + `{Name, Node} ! Msg`), and DREAM routes the
/// inbound `DOP_REG_SEND` into a local mailbox.
///
/// # What this proves (the other half of the wire)
///
/// `dream_connects_to_real_cbeam_and_round_trips` exercises DREAM as the
/// *initiator* against a real C node. This exercises DREAM as the *acceptor*:
/// the reference OTP node runs its initiator handshake (`send_name` /
/// `recv_status` / `recv_challenge` / `send_challenge_reply`) against DREAM's
/// `DistServer::accept_one`, and DREAM validates the C node's reply digest with
/// the shared cookie. A routed inbound message proves DREAM's acceptor handshake
/// interops with a real C BEAM initiator and DREAM decodes C BEAM's
/// `DOP_REG_SEND` control message + ETF payload (including the sender pid the C
/// node minted -- `NEW_PID_EXT` with the C node's real EPMD creation).
///
/// # OTP reference
///
/// Initiator handshake: `lib/kernel/src/dist_util.erl` (`handshake_we_started/1`).
/// `{Name, Node} ! Msg` over dist: `erts/emulator/beam/dist.c`
/// `erts_dsig_send_msg`'s `is_atom(remote)` arm (`DOP_REG_SEND`, op 6).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[tokio::test]
async fn real_cbeam_initiates_to_dream_acceptor() {
    use dreamvm_process::{ProcessTable, SpawnOpts};
    use dreamvm_term::ReprView;

    let Some(otp_root) = reference_otp_root() else {
        eprintln!("cbeam_peer (acceptor): reference OTP `erl` or `epmd` is unavailable; skipping");
        return;
    };

    let epmd_port = free_port();
    let _epmd = EpmdProc::start(&otp_root, epmd_port)
        .expect("the reference OTP epmd must start when the toolchain is present");

    let atom_table = Arc::new(AtomTable::default());
    let mut proc_table = ProcessTable::new(Arc::clone(&atom_table));

    // The local process that receives the inbound REG_SEND, registered under a
    // name the C node addresses.
    let target_pid = proc_table.spawn(SpawnOpts::default());
    let target_name = "dream_acc_target";
    let name_idx = atom_table.intern(target_name).expect("intern target name");
    proc_table
        .register_name(name_idx, target_pid.clone())
        .expect("register_name must succeed");

    // DREAM acceptor, EPMD-registered (visible) on the real private epmd so a
    // real `erl` node resolves DREAM by name via net_kernel.
    let epmd_addr = SocketAddr::from(([127, 0, 0, 1], epmd_port));
    let dream_node = "dream_acceptor@127.0.0.1";
    let mut server = dreamvm_distribution::DistServer::with_epmd(
        dream_node,
        COOKIE,
        Arc::clone(&atom_table),
        true, // published / visible
        epmd_addr,
    )
    .expect("valid DREAM node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM bind + EPMD registration must succeed against the real epmd");

    // The C node: after boot, a process loops sending `{ping, node()}` to the
    // DREAM registered name every 200 ms. The first send triggers net_kernel to
    // run the initiator handshake against DREAM; DREAM's `accept_one` completes
    // it. The retry loop absorbs the race between DREAM's bind and the C node's
    // first send.
    let sender_eval = format!(
        "spawn(fun Loop() -> \
           {{{target}, '{dream}'}} ! {{ping, node()}}, \
           timer:sleep(200), Loop() end), \
         io:format(\"SENDER_UP~n\", []).",
        target = target_name,
        dream = dream_node,
    );
    let _erl = ErlNode::start(
        &otp_root,
        epmd_port,
        "dream_acc_initiator@127.0.0.1",
        &sender_eval,
        "SENDER_UP",
        Duration::from_secs(20),
    )
    .expect("the pinned C-BEAM initiator must reach its readiness marker");

    // Accept the inbound handshake from the real C node (its first send to the
    // DREAM name triggers net_kernel's connect).
    let _node_key = server
        .accept_one_with_timeout(&mut listener, Duration::from_secs(10))
        .await
        .expect("DREAM must complete the acceptor handshake with the real C-BEAM initiator");
    assert_eq!(
        server.connection_count(),
        1,
        "DREAM must hold the accepted C-BEAM peer connection"
    );

    // Poll until at least one `{ping, Node}` REG_SEND routes into the mailbox.
    let mut routed = 0usize;
    for _ in 0..100 {
        routed += server
            .poll_all(&mut proc_table)
            .await
            .expect("poll_all must not error");
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        routed > 0,
        "DREAM must route at least one inbound REG_SEND from the real C-BEAM node"
    );

    // The message must be `{ping, 'dream_acc_initiator@127.0.0.1'}` -- the C
    // node's `node()` atom, proving DREAM decoded C BEAM's REG_SEND ETF payload.
    let proc = proc_table.get(&target_pid).expect("target still alive");
    let msgs = proc.inbox.peek_all();
    assert!(
        !msgs.is_empty(),
        "the routed REG_SEND must land in the mailbox"
    );

    let first = &msgs[0];
    let ReprView::Tuple(elems) = first.view() else {
        panic!("inbound message must be a 2-tuple; got a non-tuple");
    };
    assert_eq!(elems.len(), 2, "inbound message must be `{{ping, Node}}`");
    match elems[0].view() {
        ReprView::Atom(idx) => assert_eq!(
            idx.atom().as_str(),
            "ping",
            "field 0 must be the atom `ping`"
        ),
        other => panic!("field 0 must be an atom; got {other:?}"),
    }
    match elems[1].view() {
        ReprView::Atom(idx) => assert_eq!(
            idx.atom().as_str(),
            "dream_acc_initiator@127.0.0.1",
            "field 1 must be the C-BEAM initiator's node atom"
        ),
        other => panic!("field 1 must be the node atom; got {other:?}"),
    }

    drop(listener);
}

/// A real C-BEAM initiator reaches the selected acceptor's typed RegName FIFO.
#[cfg(feature = "term-heap-kernel-migration")]
#[tokio::test]
async fn real_cbeam_initiates_to_dream_acceptor() {
    let Some(otp_root) = reference_otp_root() else {
        eprintln!("cbeam_peer (acceptor): reference OTP `erl` or `epmd` is unavailable; skipping");
        return;
    };

    let epmd_port = free_port();
    let _epmd = EpmdProc::start(&otp_root, epmd_port)
        .expect("the reference OTP epmd must start when the toolchain is present");
    let atom_table = Arc::new(AtomTable::default());
    let target_name = "dream_acc_target";
    atom_table
        .intern(target_name)
        .expect("intern selected registered target");

    let dream_node = "dream_acceptor@127.0.0.1";
    let mut server = dreamvm_distribution::DistServer::with_epmd(
        dream_node,
        COOKIE,
        Arc::clone(&atom_table),
        true,
        SocketAddr::from(([127, 0, 0, 1], epmd_port)),
    )
    .expect("valid DREAM node name");
    let mut listener = server
        .bind("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("DREAM bind + EPMD registration must succeed against the real epmd");

    let domain = VmIdentityDomain::new();
    let owner = domain
        .begin_distribution_incarnation()
        .expect("fresh selected C-BEAM domain");
    let mut reservation = NodeIdentityReservation::exact(
        erly_symbols::NodeName::parse(dream_node).unwrap(),
        listener.creation(),
    )
    .expect("selected C-BEAM identity is unique");
    domain
        .activate_distribution(&owner, &mut reservation)
        .expect("activate selected C-BEAM identity");
    let (inbox, receiver) = DistInbox::new_in_domain(domain);

    let sender_eval = format!(
        "spawn(fun Loop() -> \
           {{{target}, '{dream}'}} ! {{ping, node()}}, \
           timer:sleep(200), Loop() end), \
         io:format(\"SENDER_UP~n\", []).",
        target = target_name,
        dream = dream_node,
    );
    let _erl = ErlNode::start(
        &otp_root,
        epmd_port,
        "dream_acc_initiator@127.0.0.1",
        &sender_eval,
        "SENDER_UP",
        Duration::from_secs(20),
    )
    .expect("the pinned C-BEAM initiator must reach its readiness marker");

    let (_peer_node, mut peer) = server
        .accept_peer_with_timeout(&mut listener, Duration::from_secs(10))
        .await
        .expect("DREAM acceptor must not error")
        .expect("DREAM must complete the acceptor handshake with C-BEAM");

    let mut routed = 0usize;
    for _ in 0..100 {
        let events = peer
            .poll_events(Duration::from_millis(50))
            .await
            .expect("poll selected C-BEAM acceptor");
        let outcome = peer
            .route_events_to_inbox(events, &inbox, &atom_table)
            .await
            .expect("route selected C-BEAM event");
        assert!(outcome.closed.is_none(), "C-BEAM peer remains connected");
        routed += outcome.routed;
        if routed > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(routed > 0, "C-BEAM REG_SEND must reach the selected FIFO");
    let DreamDistEvent::RegSend { to_name, message } = receiver
        .take_front()
        .expect("selected C-BEAM registered-send head")
    else {
        panic!("selected C-BEAM head must be RegSend")
    };
    assert_eq!(to_name, target_name);
    drop(message);
}
