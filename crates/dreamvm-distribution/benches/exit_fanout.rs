//! Fixed-work loopback consumer for the peer's reverse-exit fan-out.
//!
//! Run one row per process with `scalar <rounds>` or `abnormal <rounds>`. The
//! handshake is setup; the measured interval covers relationship insertion,
//! `notify_local_exit`, output draining, decoded-frame validation, and the
//! terminal wire barrier. Whole-command counters also include setup and Tokio.
//! `work_digest` is a receipt over the decoded messages, not an isolated timing
//! or allocation metric. Link exits carry the same valid five-field sequence
//! trace token; monitor exits remain tokenless.

#![allow(missing_docs)]

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use dreamvm_distribution::{DistClient, DistServer, PeerConnection};
use dreamvm_term::Pid as DreamPid;
use erly_erldist_tokio::{DistEvent, DistMessage, MonitorTarget};
use erly_etf::Term as EtfTerm;
use erly_symbols::{Atom, NodeName, Pid as ErlPid, Ref as ErlRef};

const COOKIE: &str = "dreamvm_exit_fanout_bench";
const LINK_COUNT: usize = 8;
const MONITOR_COUNT: usize = 8;
const LARGE_REASON_BYTES: usize = 16 * 1024;
const DEFAULT_ROUNDS: u32 = 32;
const MAX_ROUNDS: u32 = 256;
const READ_WINDOW: Duration = Duration::from_millis(50);
const WORKLOAD_DEADLINE: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
enum Row {
    Scalar,
    Abnormal,
}

impl Row {
    fn parse(value: &str) -> Self {
        match value {
            "scalar" => Self::Scalar,
            "abnormal" => Self::Abnormal,
            _ => panic!("row must be `scalar` or `abnormal`"),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Scalar => "scalar",
            Self::Abnormal => "abnormal",
        }
    }

    fn reason(self, round: u32) -> EtfTerm {
        match self {
            Self::Scalar => EtfTerm::Atom(Atom::known("fanout_exit")),
            Self::Abnormal => {
                let mut bytes = vec![0x5a; LARGE_REASON_BYTES];
                bytes[..4].copy_from_slice(&round.to_be_bytes());
                EtfTerm::Tuple(vec![
                    EtfTerm::Atom(Atom::known("error")),
                    EtfTerm::Binary(bytes),
                ])
            }
        }
    }
}

#[derive(Clone)]
struct PeerIds {
    local: DreamPid,
    local_wire: ErlPid,
    trace_token: EtfTerm,
    links: Vec<ErlPid>,
    monitors: Vec<(ErlRef, ErlPid)>,
    barrier: DreamPid,
    barrier_wire: ErlPid,
}

fn peer_ids(client_node: &NodeName, server_node: &NodeName) -> PeerIds {
    let client_atom: Atom = client_node.as_str().parse().expect("client node atom");
    let server_atom: Atom = server_node.as_str().parse().expect("server node atom");
    let local_wire = ErlPid::new(client_atom, 10, 0, 1);
    let local = DreamPid::external(local_wire.clone());
    let trace_token = EtfTerm::Tuple(vec![
        EtfTerm::SmallInteger(1),
        EtfTerm::Atom(Atom::known("fanout_trace")),
        EtfTerm::Integer(42),
        EtfTerm::Pid(local_wire.clone()),
        EtfTerm::Integer(1),
    ]);
    let links = (0..LINK_COUNT)
        .map(|index| ErlPid::new(server_atom.clone(), 100 + index as u32, 0, 1))
        .collect();
    let monitors = (0..MONITOR_COUNT)
        .map(|index| {
            let reference = ErlRef::new(server_atom.clone(), 1, &[200 + index as u32])
                .expect("valid benchmark monitor reference");
            let watcher = ErlPid::new(server_atom.clone(), 300 + index as u32, 0, 1);
            (reference, watcher)
        })
        .collect();
    let barrier_wire = ErlPid::new(server_atom, 400, 0, 1);

    PeerIds {
        local,
        local_wire,
        trace_token,
        links,
        monitors,
        barrier: DreamPid::external(barrier_wire.clone()),
        barrier_wire,
    }
}

async fn connected_peers() -> (PeerConnection, PeerConnection, PeerIds) {
    let client_name = NodeName::parse("fanout_client@127.0.0.1").expect("client node name");
    let server_name = NodeName::parse("fanout_server@127.0.0.1").expect("server node name");
    let mut server = DistServer::new(server_name.as_str(), COOKIE).expect("construct server");
    let mut listener = server
        .bind_without_epmd("127.0.0.1:0".parse::<SocketAddr>().unwrap())
        .await
        .expect("bind loopback distribution listener");
    let address = SocketAddr::from(([127, 0, 0, 1], listener.epmd_registered_port()));
    let client = DistClient::new(client_name.as_str(), COOKIE).expect("construct client");
    let accepting = server.accept_peer(&mut listener);
    let connecting = client.connect_peer_at(&server_name, address);
    let (accepted, connected) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(accepting, connecting)
    })
    .await
    .expect("loopback distribution handshake timed out");
    let (_, receiver) = accepted.expect("accept loopback distribution peer");
    let sender = connected.expect("connect loopback distribution peer");
    let ids = peer_ids(&client_name, &server_name);
    (sender, receiver, ids)
}

fn insert_relationships(peer: &mut PeerConnection, ids: &PeerIds) {
    for remote in &ids.links {
        peer.dist_links.insert(ids.local.clone(), remote.clone());
    }
    for (reference, watcher) in &ids.monitors {
        peer.dist_monitors
            .insert(reference.clone(), ids.local.clone(), watcher.clone());
    }
}

async fn flush_pending(peer: &mut PeerConnection, deadline: Instant) {
    while peer.pending_write_bytes() != 0 {
        assert!(Instant::now() < deadline, "loopback output did not drain");
        peer.backstop_flush().expect("flush pending control output");
        if peer.pending_write_bytes() != 0 {
            tokio::task::yield_now().await;
        }
    }
}

fn digest_bytes(digest: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *digest ^= u64::from(*byte);
        *digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
}

fn digest_u32(digest: &mut u64, value: u32) {
    digest_bytes(digest, &value.to_be_bytes());
}

fn digest_pid(digest: &mut u64, pid: &ErlPid) {
    digest_bytes(digest, pid.node().as_str().as_bytes());
    digest_u32(digest, pid.id());
    digest_u32(digest, pid.serial());
    digest_u32(digest, pid.creation());
}

fn digest_ref(digest: &mut u64, reference: &ErlRef) {
    digest_bytes(digest, reference.node().as_str().as_bytes());
    digest_u32(digest, reference.creation());
    digest_u32(digest, reference.ids().len() as u32);
    for id in reference.ids() {
        digest_u32(digest, *id);
    }
}

fn verify_reason(actual: &EtfTerm, expected: &EtfTerm, digest: &mut u64) {
    match (actual, expected) {
        (EtfTerm::Atom(actual), EtfTerm::Atom(expected)) => {
            assert_eq!(actual, expected, "decoded exit reason atom");
            digest_bytes(digest, &[0]);
            digest_bytes(digest, actual.as_str().as_bytes());
        }
        (EtfTerm::SmallInteger(actual), EtfTerm::SmallInteger(expected)) => {
            assert_eq!(actual, expected, "decoded small integer term");
            digest_bytes(digest, &[6, *actual]);
        }
        (EtfTerm::Integer(actual), EtfTerm::Integer(expected)) => {
            assert_eq!(actual, expected, "decoded integer term");
            digest_bytes(digest, &[7]);
            digest_bytes(digest, &actual.to_be_bytes());
        }
        (EtfTerm::Pid(actual), EtfTerm::Pid(expected)) => {
            assert_eq!(actual, expected, "decoded pid term");
            digest_bytes(digest, &[8]);
            digest_pid(digest, actual);
        }
        (EtfTerm::Binary(actual), EtfTerm::Binary(expected)) => {
            assert_eq!(actual.len(), expected.len(), "decoded binary reason length");
            digest_bytes(digest, &[1]);
            for (actual, expected) in actual.iter().zip(expected) {
                assert_eq!(actual, expected, "decoded binary reason byte");
                digest_bytes(digest, std::slice::from_ref(actual));
            }
        }
        (EtfTerm::Tuple(actual), EtfTerm::Tuple(expected)) => {
            assert_eq!(actual.len(), expected.len(), "decoded reason tuple arity");
            digest_bytes(digest, &[2]);
            for (actual, expected) in actual.iter().zip(expected) {
                verify_reason(actual, expected, digest);
            }
        }
        _ => panic!("decoded exit reason had a different ETF shape"),
    }
}

fn verify_fanout_message(
    message: &DistMessage,
    index: usize,
    ids: &PeerIds,
    expected_reason: &EtfTerm,
    expected_trace_token: &EtfTerm,
    digest: &mut u64,
) {
    if index < LINK_COUNT {
        let target = &ids.links[index];
        let DistMessage::PayloadExit {
            from,
            to,
            reason,
            trace_token,
        } = message
        else {
            panic!("expected payload link-exit at fanout index {index}: {message:?}");
        };
        assert_eq!(from, &ids.local_wire, "link-exit sender");
        assert_eq!(to, target, "link-exit recipient order");
        let Some(trace_token) = trace_token else {
            panic!("expected link-death trace token");
        };
        digest_bytes(digest, &[3]);
        digest_pid(digest, from);
        digest_pid(digest, to);
        verify_reason(reason, expected_reason, digest);
        verify_reason(trace_token, expected_trace_token, digest);
        return;
    }

    let monitor_index = index - LINK_COUNT;
    let (reference, watcher) = &ids.monitors[monitor_index];
    let DistMessage::PayloadMonitorPExit {
        from,
        to,
        ref_,
        reason,
    } = message
    else {
        panic!("expected payload monitor-exit at fanout index {index}: {message:?}");
    };
    let MonitorTarget::Pid(monitored) = from else {
        panic!("expected monitored pid target, received {from:?}");
    };
    assert_eq!(monitored, &ids.local_wire, "monitor-exit monitored pid");
    assert_eq!(to, watcher, "monitor watcher order");
    assert_eq!(ref_, reference, "monitor reference");
    digest_bytes(digest, &[4]);
    digest_pid(digest, monitored);
    digest_pid(digest, to);
    digest_ref(digest, ref_);
    verify_reason(reason, expected_reason, digest);
}

async fn verify_wire(
    mut receiver: PeerConnection,
    rounds: u32,
    ids: PeerIds,
    expected_reasons: Vec<EtfTerm>,
) -> (usize, u64) {
    let deadline = Instant::now() + WORKLOAD_DEADLINE;
    let fanout_per_round = LINK_COUNT + MONITOR_COUNT;
    let expected_fanout = rounds as usize * fanout_per_round;
    let mut received = 0usize;
    let mut barrier_seen = false;
    let mut digest = 0xcbf2_9ce4_8422_2325;

    while !barrier_seen {
        assert!(Instant::now() < deadline, "loopback receiver timed out");
        let events = receiver
            .poll_events(READ_WINDOW)
            .await
            .expect("poll loopback exit fanout");
        for event in events {
            match event {
                DistEvent::Message(message) if !barrier_seen => {
                    if received < expected_fanout {
                        let round = received / fanout_per_round;
                        let index = received % fanout_per_round;
                        verify_fanout_message(
                            &message,
                            index,
                            &ids,
                            &expected_reasons[round],
                            &ids.trace_token,
                            &mut digest,
                        );
                        received += 1;
                    } else {
                        assert!(
                            matches!(
                                &*message,
                                DistMessage::Link { from, to }
                                    if from == &ids.local_wire && to == &ids.barrier_wire
                            ),
                            "expected terminal link barrier, received {message:?}"
                        );
                        digest_bytes(&mut digest, &[5]);
                        digest_pid(&mut digest, &ids.local_wire);
                        digest_pid(&mut digest, &ids.barrier_wire);
                        barrier_seen = true;
                    }
                }
                DistEvent::Tick if !barrier_seen => {}
                DistEvent::Message(message) => {
                    panic!("unexpected frame after terminal barrier: {message:?}")
                }
                event => panic!("unexpected distribution event: {event:?}"),
            }
        }
    }

    assert_eq!(received, expected_fanout, "exact reverse-exit frame count");
    (received, digest)
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    let mut args = std::env::args().skip(1);
    let row = Row::parse(&args.next().unwrap_or_else(|| "scalar".to_owned()));
    let rounds = args
        .next()
        .map(|value| value.parse::<u32>().expect("round count is an integer"))
        .unwrap_or(DEFAULT_ROUNDS);
    assert!(
        rounds > 0 && rounds <= MAX_ROUNDS,
        "rounds must be in 1..={MAX_ROUNDS}"
    );
    assert!(args.next().is_none(), "unexpected benchmark arguments");

    let (mut sender, receiver, ids) = connected_peers().await;
    let expected_reasons = (0..rounds).map(|round| row.reason(round)).collect();
    let receiver_task = tokio::spawn(verify_wire(receiver, rounds, ids.clone(), expected_reasons));

    let started = Instant::now();
    let deadline = started + WORKLOAD_DEADLINE;
    for round in 0..rounds {
        insert_relationships(&mut sender, &ids);
        let reason = row.reason(round);
        sender
            .notify_local_exit(&ids.local, &reason, Some(&ids.trace_token))
            .await
            .expect("notify every recorded link and monitor");
        assert!(
            sender.dist_links.is_empty(),
            "successful exit retires links"
        );
        assert!(
            sender.dist_monitors.is_empty(),
            "successful exit retires monitors"
        );
        flush_pending(&mut sender, deadline).await;
        tokio::task::yield_now().await;
    }

    sender
        .send_link(&ids.local, &ids.barrier)
        .await
        .expect("send terminal wire barrier after the fanout");
    flush_pending(&mut sender, deadline).await;
    sender.dist_links.remove_local(&ids.local);

    let (received, digest) = receiver_task.await.expect("receiver task completed");
    let elapsed = started.elapsed();
    let expected = rounds as usize * (LINK_COUNT + MONITOR_COUNT);
    assert_eq!(received, expected, "all fanout frames were validated");
    println!(
        "row={} rounds={rounds} links={LINK_COUNT} monitors={MONITOR_COUNT} frames={received} elapsed_ms={:.3}",
        row.label(),
        elapsed.as_secs_f64() * 1000.0
    );
    println!(
        "work_digest=exit-fanout-{}-{rounds}-{digest:016x}",
        row.label()
    );
}
