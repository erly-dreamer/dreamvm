//! Small-message distribution round-trip benchmark, and the decomposition
//! that says where the round trip actually goes.
//!
//! # Why this exists
//!
//! dreamvm's perf experiments attribute the residual small-message RTT to
//! per-round-trip syscall and async-task-wakeup overhead rather than CPU work,
//! and the backlog proposed an `io_uring` socket backend to collapse it. The
//! dreamvm workspace's ADR 0009 (feature-gated unsafe performance paths) sets
//! a >=20% improvement criterion before such a backend may ship. That
//! criterion is only decidable against a measured baseline that says which
//! part of the RTT a socket backend could address at all.
//!
//! So this bench does not just time the RTT: it decomposes it. The finding is
//! recorded in ADR 0037 and in the crate scope doc's Performance budget.
//!
//! # The measurements
//!
//! `dist_rtt` -- a full `DistConnection` ping-pong: encode, write, read,
//! decode, twice.
//!
//! - `tcp` -- loopback TCP on a **multi-thread** tokio runtime. The crate's
//!   declared runtime stance, and the workload of record.
//! - `tcp_current_thread` -- byte-identical work on a **current-thread**
//!   runtime. The only thing that differs is which scheduler delivers the
//!   read completion.
//! - `duplex` -- the same ping-pong over `tokio::io::duplex`. No socket, no
//!   syscall, no reactor: the **codec + state-machine floor**, i.e. whatever
//!   a perfect zero-cost transport would leave behind.
//!
//! `transport_floor` -- the same number of bytes with no dist codec at all,
//! so the socket cost can be priced on its own.
//!
//! - `blocking_tcp` -- blocking `std::net` sockets. No reactor, no futures:
//!   the irreducible kernel cost of moving the bytes.
//! - `tokio_tcp` -- the async equivalent driven from a single task, reading
//!   into an exactly-sized buffer. In this shape the reply has typically
//!   already landed when the read is issued, so tokio's cached readiness lets
//!   it complete without parking. It is the *optimistic* async floor, not the
//!   production one.
//! - `tokio_tcp_tasked` -- the echo side on its own task, so each direction
//!   genuinely parks and is woken by the reactor. `tasked - tokio_tcp` prices
//!   one park/unpark pair, which is what a real peer costs.
//!
//! # Reading the result
//!
//! A socket backend can only address the part of `dist_rtt/tcp` that is not
//! `dist_rtt/duplex`, and within that only the part that is not the kernel
//! cost `blocking_tcp` also pays. The `tcp` / `tcp_current_thread` pair
//! prices the remainder: it is scheduler wakeup, not syscall entry, and it
//! does not move when the socket backend changes -- an `io_uring` completion
//! is delivered to a parked tokio task through exactly the same scheduler
//! path an epoll readiness event is, unless the ring is busy-polled inline
//! (which the pool-tier idle-CPU budget in
//! `docs/stewardship/performance-bar.md` rules out).
//!
//! # Known limitations
//!
//! - Both ends of the connection are driven from one task in one process.
//!   That is what makes `tokio_tcp` able to skip the park, and it is why
//!   `tokio_tcp_tasked` exists beside it. The `dist_rtt` variants do park
//!   (measured: ~2 voluntary context switches per round trip under the
//!   multi-thread runtime, none under current-thread), so the dist numbers
//!   are not affected by that particular artefact.
//! - The runtime is otherwise idle, so a wakeup always finds a parked worker.
//!   Under real load a woken task may be picked up from a run queue without a
//!   thread wakeup, which would shrink the scheduler share. The number here
//!   is the idle-runtime case; the loaded case is not measured.
//! - Loopback has no NIC, no interrupt, and no wire latency, so it flatters
//!   the syscall share relative to a real two-host cluster -- in the
//!   direction that makes an alternate socket backend look *better* than it
//!   would be in production, not worse.

use std::hint::black_box;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use erly_erldist::{AsyncAdapter, DFlags, DistMessage, HandshakeIdentity, HandshakeRole, PeerInfo};
use erly_erldist_tokio::{
    AcceptDecision, AcceptOptions, ConnectOptions, DistConnection, accept_with_stream,
    connect_with_stream,
};
use erly_etf::Term;
use erly_symbols::{Atom, NodeName, Pid};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream, duplex};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::{Builder, Runtime};

const COOKIE: &str = "benchcookie";

/// Duplex pipe capacity. Large enough that a small dist frame never blocks
/// the writer, so the duplex variant measures codec work and not flow control.
const DUPLEX_CAPACITY: usize = 64 * 1024;

/// Ping-pongs run before each timed region so the outbound atom cache has
/// settled and the measured frames are steady-state rather than first-send.
const WARMUP_ROUND_TRIPS: usize = 64;

const INITIATOR: &str = "initiator@127.0.0.1";
const ACCEPTOR: &str = "acceptor@127.0.0.1";

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn identities() -> (HandshakeIdentity, HandshakeIdentity) {
    let initiator = HandshakeIdentity::new(
        NodeName::parse(INITIATOR).expect("valid initiator node name"),
        1,
        HandshakeRole::Initiator,
        DFlags::default(),
    );
    let acceptor = HandshakeIdentity::new(
        NodeName::parse(ACCEPTOR).expect("valid acceptor node name"),
        2,
        HandshakeRole::Acceptor,
        DFlags::default(),
    );
    (initiator, acceptor)
}

/// Long `net_ticktime` so no tick frame lands inside a timed region; a tick
/// would add a write the round trip did not ask for and show up as variance.
fn connect_options() -> ConnectOptions {
    ConnectOptions {
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(3600),
        ..Default::default()
    }
}

fn accept_options() -> AcceptOptions {
    AcceptOptions {
        handshake_timeout: Duration::from_secs(10),
        net_ticktime: Duration::from_secs(3600),
        ..Default::default()
    }
}

fn bench_pid(node: &str, creation: u32) -> Pid {
    Pid::new(
        Atom::from_latin1(node.as_bytes()).expect("node atom is valid latin-1"),
        1,
        0,
        creation,
    )
}

/// A small application message: `DistMessage::Send` carrying a single atom.
///
/// The shape an RPC reply or a `gen_server` cast takes on the wire, and the
/// small-message workload the RTT residual was attributed to.
fn small_message(to: &Pid, payload: &Atom) -> DistMessage {
    DistMessage::Send {
        to: to.clone(),
        message: Term::Atom(payload.clone()),
        trace_token: None,
    }
}

// ---------------------------------------------------------------------------
// Connection pairs
// ---------------------------------------------------------------------------

/// Complete a dist handshake over an already-connected stream pair and return
/// both live connections.
async fn dist_pair<S>(client_stream: S, server_stream: S) -> (DistConnection<S>, DistConnection<S>)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (init_id, acc_id) = identities();
    let peer_name = acc_id.node_name.clone();

    let accept_handle = tokio::spawn(async move {
        accept_with_stream(
            server_stream,
            &acc_id,
            COOKIE,
            &accept_options(),
            &(|_: &NodeName| AcceptDecision::Accept),
        )
        .await
        .expect("acceptor-side handshake completes")
    });

    let client = connect_with_stream(
        client_stream,
        &init_id,
        &peer_name,
        COOKIE,
        &connect_options(),
    )
    .await
    .expect("initiator-side handshake completes");

    let server = accept_handle.await.expect("acceptor task did not panic");
    (client, server)
}

async fn tcp_dist_pair() -> (DistConnection<TcpStream>, DistConnection<TcpStream>) {
    let (client_stream, server_stream) = loopback_pair().await;
    dist_pair(client_stream, server_stream).await
}

async fn duplex_dist_pair() -> (DistConnection<DuplexStream>, DistConnection<DuplexStream>) {
    let (client_stream, server_stream) = duplex(DUPLEX_CAPACITY);
    dist_pair(client_stream, server_stream).await
}

/// A connected loopback TCP pair with `TCP_NODELAY` set on both ends, matching
/// what the crate's own `connect` / `accept` paths do (OTP sets it on every
/// distribution socket).
async fn loopback_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener has a local address");
    let accept_handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept loopback connection");
        stream.set_nodelay(true).ok();
        stream
    });
    let client = TcpStream::connect(addr).await.expect("connect to loopback");
    client.set_nodelay(true).ok();
    let server = accept_handle.await.expect("accept task did not panic");
    (client, server)
}

// ---------------------------------------------------------------------------
// The round trip
// ---------------------------------------------------------------------------

/// Poll until at least one event surfaces.
///
/// A single `poll` returns whatever one read produced; a small frame arrives
/// whole in practice, but looping keeps the benchmark honest if a read ever
/// lands short of a frame boundary rather than silently timing a no-op.
async fn poll_one<S>(conn: &mut DistConnection<S>) -> usize
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    loop {
        let events = conn
            .poll_with_timeout(Duration::from_secs(10))
            .await
            .expect("poll on a live loopback peer does not error");
        if !events.is_empty() {
            return events.len();
        }
    }
}

/// One small-message round trip: client sends, server receives and replies,
/// client receives the reply.
async fn dist_round_trip<S>(
    client: &mut DistConnection<S>,
    server: &mut DistConnection<S>,
    to_server: &Pid,
    to_client: &Pid,
    payload: &Atom,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    client
        .send(small_message(to_server, payload))
        .await
        .expect("client send");
    black_box(poll_one(server).await);
    server
        .send(small_message(to_client, payload))
        .await
        .expect("server send");
    black_box(poll_one(client).await);
}

/// Run `iters` timed round trips over a freshly built pair, after a warm-up
/// that settles the atom cache. Returns only the timed span, so the handshake
/// and warm-up stay outside the measurement.
async fn timed_round_trips<S>(pair: (DistConnection<S>, DistConnection<S>), iters: u64) -> Duration
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let (mut client, mut server) = pair;
    let to_server = bench_pid(ACCEPTOR, server.local_creation());
    let to_client = bench_pid(INITIATOR, client.local_creation());
    let payload = Atom::from_latin1(b"ping").expect("payload atom is valid latin-1");

    for _ in 0..WARMUP_ROUND_TRIPS {
        dist_round_trip(&mut client, &mut server, &to_server, &to_client, &payload).await;
    }
    let start = Instant::now();
    for _ in 0..iters {
        dist_round_trip(&mut client, &mut server, &to_server, &to_client, &payload).await;
    }
    start.elapsed()
}

/// The steady-state encoded frame size of the ping message, so the
/// transport-floor benchmarks move the same number of bytes as the dist RTT.
async fn steady_state_frame_bytes() -> usize {
    let (mut client, mut server) = duplex_dist_pair().await;
    let to_server = bench_pid(ACCEPTOR, server.local_creation());
    let to_client = bench_pid(INITIATOR, client.local_creation());
    let payload = Atom::from_latin1(b"ping").expect("payload atom is valid latin-1");

    for _ in 0..WARMUP_ROUND_TRIPS {
        dist_round_trip(&mut client, &mut server, &to_server, &to_client, &payload).await;
    }

    const SAMPLES: usize = 64;
    let before = client.stats().bytes_sent;
    for _ in 0..SAMPLES {
        dist_round_trip(&mut client, &mut server, &to_server, &to_client, &payload).await;
    }
    ((client.stats().bytes_sent - before) / SAMPLES as u64) as usize
}

// ---------------------------------------------------------------------------
// dist_rtt
// ---------------------------------------------------------------------------

fn bench_dist_rtt(c: &mut Criterion) {
    let multi_thread = Runtime::new().expect("build multi-thread tokio runtime");
    let current_thread = Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build current-thread tokio runtime");

    let mut group = c.benchmark_group("dist_rtt");

    group.bench_function("tcp", |b| {
        b.iter_custom(|iters| {
            multi_thread
                .block_on(async move { timed_round_trips(tcp_dist_pair().await, iters).await })
        });
    });

    group.bench_function("tcp_current_thread", |b| {
        b.iter_custom(|iters| {
            current_thread
                .block_on(async move { timed_round_trips(tcp_dist_pair().await, iters).await })
        });
    });

    group.bench_function("duplex", |b| {
        b.iter_custom(|iters| {
            multi_thread
                .block_on(async move { timed_round_trips(duplex_dist_pair().await, iters).await })
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// transport_floor
// ---------------------------------------------------------------------------

async fn raw_round_trip(client: &mut TcpStream, server: &mut TcpStream, payload: &[u8]) {
    let mut scratch = vec![0u8; payload.len()];
    client.write_all(payload).await.expect("client write");
    server.read_exact(&mut scratch).await.expect("server read");
    server.write_all(&scratch).await.expect("server echo write");
    client.read_exact(&mut scratch).await.expect("client read");
    black_box(&scratch);
}

fn bench_transport_floor(c: &mut Criterion) {
    let rt = Runtime::new().expect("build multi-thread tokio runtime");
    let frame_bytes = rt.block_on(steady_state_frame_bytes());
    println!("steady-state dist frame: {frame_bytes} bytes per ping");
    let payload = vec![0xA5u8; frame_bytes];

    let mut group = c.benchmark_group("transport_floor");

    // Blocking std::net: the same syscalls with no reactor and no futures.
    group.bench_function("blocking_tcp", |b| {
        b.iter_custom(|iters| {
            let listener =
                std::net::TcpListener::bind("127.0.0.1:0").expect("bind blocking listener");
            let addr = listener.local_addr().expect("listener address");
            let accept = std::thread::spawn(move || {
                let (stream, _) = listener.accept().expect("accept blocking connection");
                stream.set_nodelay(true).ok();
                stream
            });
            let mut client = std::net::TcpStream::connect(addr).expect("connect blocking");
            client.set_nodelay(true).ok();
            let mut server = accept.join().expect("accept thread did not panic");

            let mut scratch = vec![0u8; payload.len()];
            let mut one = |client: &mut std::net::TcpStream, server: &mut std::net::TcpStream| {
                client.write_all(&payload).expect("client write");
                server.read_exact(&mut scratch).expect("server read");
                server.write_all(&scratch).expect("server echo");
                client.read_exact(&mut scratch).expect("client read");
                black_box(&scratch);
            };
            for _ in 0..WARMUP_ROUND_TRIPS {
                one(&mut client, &mut server);
            }
            let start = Instant::now();
            for _ in 0..iters {
                one(&mut client, &mut server);
            }
            start.elapsed()
        });
    });

    // Same-task async ping-pong: raw syscalls plus the future machinery, with
    // the reply usually already readable so no park happens.
    group.bench_function("tokio_tcp", |b| {
        b.iter_custom(|iters| {
            rt.block_on(async {
                let (mut client, mut server) = loopback_pair().await;
                for _ in 0..WARMUP_ROUND_TRIPS {
                    raw_round_trip(&mut client, &mut server, &payload).await;
                }
                let start = Instant::now();
                for _ in 0..iters {
                    raw_round_trip(&mut client, &mut server, &payload).await;
                }
                start.elapsed()
            })
        });
    });

    // Echo side on its own task: the reply crosses the reactor and the
    // scheduler, so this pays a real park/unpark per direction.
    group.bench_function("tokio_tcp_tasked", |b| {
        b.iter_custom(|iters| {
            rt.block_on(async {
                let (mut client, mut server) = loopback_pair().await;
                let echo_len = payload.len();
                let total = WARMUP_ROUND_TRIPS as u64 + iters;
                let echo = tokio::spawn(async move {
                    let mut scratch = vec![0u8; echo_len];
                    for _ in 0..total {
                        if server.read_exact(&mut scratch).await.is_err() {
                            return;
                        }
                        if server.write_all(&scratch).await.is_err() {
                            return;
                        }
                    }
                });

                let mut scratch = vec![0u8; payload.len()];
                for _ in 0..WARMUP_ROUND_TRIPS {
                    client.write_all(&payload).await.expect("client write");
                    client.read_exact(&mut scratch).await.expect("client read");
                }
                let start = Instant::now();
                for _ in 0..iters {
                    client.write_all(&payload).await.expect("client write");
                    client.read_exact(&mut scratch).await.expect("client read");
                    black_box(&scratch);
                }
                let elapsed = start.elapsed();
                drop(client);
                let _ = echo.await;
                elapsed
            })
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Fixture sanity
// ---------------------------------------------------------------------------

/// Not a benchmark: asserts once, at startup, that the fixture pair really
/// completed a dist handshake and moved a real message. Without this a broken
/// fixture would time an error path and report a very good number for doing
/// nothing.
fn assert_fixture_is_live() {
    let rt = Runtime::new().expect("build tokio runtime");
    rt.block_on(async {
        let (mut client, mut server) = tcp_dist_pair().await;
        let client_peer: &PeerInfo = client.peer();
        assert_eq!(
            client_peer.name,
            NodeName::parse(ACCEPTOR).expect("valid acceptor node name"),
            "the benchmark fixture must be a completed dist handshake"
        );
        let to_server = bench_pid(ACCEPTOR, server.local_creation());
        let to_client = bench_pid(INITIATOR, client.local_creation());
        let payload = Atom::from_latin1(b"ping").expect("payload atom is valid latin-1");
        dist_round_trip(&mut client, &mut server, &to_server, &to_client, &payload).await;
        assert!(
            client.stats().messages_received >= 1 && server.stats().messages_received >= 1,
            "the benchmark round trip must move a real message in both directions"
        );
    });
}

fn benches(c: &mut Criterion) {
    assert_fixture_is_live();
    bench_dist_rtt(c);
    bench_transport_floor(c);
}

criterion_group!(dist_rtt, benches);
criterion_main!(dist_rtt);
