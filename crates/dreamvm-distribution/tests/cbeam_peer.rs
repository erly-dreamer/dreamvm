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

use dreamvm_resources::{DistEvent as DreamDistEvent, DistInbox};

use dreamvm_term::{NodeIdentityReservation, VmIdentityDomain};
use dreamvm_test_toolchain::free_port;
use erly_erldist::DFlag;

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

fn preencoded(term: &EtfTerm) -> PreencodedEtfTerm {
    let mut body = Vec::new();
    erly_etf::encode_term(term, &mut body);
    PreencodedEtfTerm::try_from_chunks(vec![body.into_boxed_slice()])
        .expect("one canonical ETF term body")
}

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

/// A real C-BEAM initiator reaches the selected acceptor's typed RegName FIFO.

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
    peer.bind_inbound_domain(inbox.identity_domain())
        .expect("bind the accepted connection to its exact receiving VM");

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
