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
//! So this bench does not just time the RTT: it decomposes it. ADR 0037
//! declined the backend on that decomposition; ADR 0038 corrected the
//! decomposition and upheld the decline. Both, plus the crate scope doc's
//! Performance budget, carry the numbers.
//!
//! # The measurements
//!
//! `dist_rtt` -- a full `DistConnection` ping-pong: encode, write, read,
//! decode, twice. The five variants differ only in **where the driving
//! future runs**, which ADR 0038 found to matter more than anything else
//! in this benchmark.
//!
//! - `tcp` -- loopback TCP on a **multi-thread** runtime, driven from
//!   `Runtime::block_on`. This is the shape ADR 0037 measured and called the
//!   workload of record; ADR 0038 established that it is neither. `block_on`
//!   polls the future on the **calling** thread, which is not a worker and
//!   never owns the I/O driver, so every readiness event is a cross-thread
//!   handoff. Keep it as the anti-pattern's price tag, not as a target.
//! - `tcp_spawned` -- the **same future** on the **same runtime**, reached
//!   through `tokio::spawn`. `tcp` against `tcp_spawned` prices the
//!   placement mistake and nothing else.
//! - `tcp_two_tasks` -- one task per connection end, on the multi-thread
//!   runtime. The production shape: a wake crosses a task boundary and can
//!   cross a worker.
//! - `tcp_current_thread` / `tcp_current_thread_two_tasks` -- byte-identical
//!   work on a **current-thread** runtime, in the `block_on` and two-task
//!   shapes. `tcp_two_tasks` against `tcp_current_thread_two_tasks` is the
//!   honest runtime-flavour comparison.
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
//! Read the paired ratios, never the absolute deltas -- point estimates on
//! the reference host move 12-49% run to run on identical binaries.
//!
//! Two pairs carry the findings:
//!
//! - `tcp` against `tcp_spawned` prices driver **placement**. On the
//!   reference host it is ~59%: the largest single term in this benchmark,
//!   and entirely avoidable by not calling `Runtime::block_on` on a
//!   multi-thread runtime.
//! - `tcp_two_tasks` against `tcp_current_thread_two_tasks` prices the
//!   **runtime flavour**, once placement is right. ~10% on loopback, and it
//!   shrinks with every microsecond of real path latency.
//!
//! A socket backend can only address the part of the round trip that is not
//! `duplex` (codec) and not the kernel cost `blocking_tcp` also pays. It
//! cannot reach either pair above: an `io_uring` completion is delivered to a
//! tokio task through exactly the same scheduler path an epoll readiness
//! event is. ADR 0037 declined it; ADR 0038 re-derives the margin against the
//! corrected baseline and upholds the decline.
//!
//! # Known limitations
//!
//! - The runtime is otherwise idle. Under CPU-bound load the dist task
//!   queues behind it, which a dedicated current-thread runtime on its own
//!   thread avoids -- worth ~40% at an equal OS-thread budget, and an
//!   isolation effect rather than a scheduler one (both shapes record zero
//!   parks). Not benchmarked here; the evidence is in ADR 0038.
//! - Loopback has no NIC, no interrupt, and no wire latency, so it flatters
//!   the syscall share relative to a real two-host cluster -- in the
//!   direction that makes an alternate socket backend look *better* than it
//!   would be in production, not worse. It also inflates the runtime-flavour
//!   share: over a veth pair the same pair measures ~18%, and with 50 us of
//!   netem delay it collapses to under 1%.
//! - Both ends live in one process, so a wake never crosses a kernel
//!   boundary the way it would against a real BEAM peer, whose `dist_util`
//!   loop has its own wake latency none of these shapes include.

use std::hint::black_box;
use std::io::{Read, Write};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use erly_dist::tokio::{
    AcceptDecision, AcceptOptions, ConnectOptions, DistConnection, accept_with_stream,
    connect_with_stream,
};
use erly_dist::{
    AsyncAdapter, DFlags, DistEvent, DistMessage, HandshakeIdentity, HandshakeRole, PeerInfo,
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

/// Aggregate bound for one ping receive inside a sample. A quiet peer that
/// never delivers the expected message fails the fixture here instead of
/// parking the benchmark forever; each individual read window inside a
/// `poll` is still 10 s.
const PING_DEADLINE: Duration = Duration::from_secs(30);

/// Aggregate bound for one whole `iter_custom` sample (setup, warm-up, and
/// timed region). A stalled peer fails the sample instead of hanging the
/// benchmark.
const SAMPLE_DEADLINE: Duration = Duration::from_secs(60);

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
/// The floor for the small-message workload the RTT residual was attributed
/// to: a scalar payload with no structure to encode, so the measured time is
/// almost entirely framing, handshake bookkeeping, and transport.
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
        stream
            .set_nodelay(true)
            .expect("TCP_NODELAY on the benchmark socket");
        stream
    });
    let client = TcpStream::connect(addr).await.expect("connect to loopback");
    client
        .set_nodelay(true)
        .expect("TCP_NODELAY on the benchmark socket");
    let server = accept_handle.await.expect("accept task did not panic");
    (client, server)
}

// ---------------------------------------------------------------------------
// The round trip
// ---------------------------------------------------------------------------

/// Poll until the expected ping payload surfaces, with an aggregate bound.
///
/// The completion predicate is the expected message, not merely "some
/// event arrived": a peer close or decode failure is a fixture failure and
/// must never satisfy a receive.
async fn poll_ping<S>(conn: &mut DistConnection<S>, payload: &Atom)
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let deadline = Instant::now() + PING_DEADLINE;
    let expected = Term::Atom(payload.clone());
    loop {
        let events = conn
            .poll_with_timeout(Duration::from_secs(10))
            .await
            .unwrap_or_else(|e| panic!("poll on a live loopback peer errored: {e}"));
        for event in events {
            match event {
                DistEvent::Message(msg) if matches!(&*msg, DistMessage::Send { message, .. } if *message == expected) =>
                {
                    return;
                }
                DistEvent::Closed { reason } => {
                    panic!("benchmark peer closed mid-ping: {reason:?}")
                }
                DistEvent::BadFrame { source } => {
                    panic!("benchmark peer decode failure: {source}")
                }
                _ => {}
            }
        }
        assert!(
            Instant::now() < deadline,
            "a benchmark ping did not complete within {PING_DEADLINE:?}"
        );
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
    poll_ping(server, payload).await;
    server
        .send(small_message(to_client, payload))
        .await
        .expect("server send");
    poll_ping(client, payload).await;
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

/// Run `iters` timed round trips with **each connection end on its own
/// task**, which is the shape a real caller has: our side is one task, the
/// peer is somewhere else entirely, and a wake therefore crosses a task
/// boundary rather than being consumed by the same future that caused it.
///
/// `timed_round_trips` drives both ends from one task, which lets tokio's
/// cached readiness satisfy the second half of the round trip without ever
/// yielding. That is fine for pricing the codec, and misleading for pricing
/// the scheduler.
/// Aborts a spawned helper task if the driving future is cancelled (for
/// example by [`SAMPLE_DEADLINE`]) or unwinds before awaiting it.
struct AbortOnDrop(Option<tokio::task::JoinHandle<()>>);

impl AbortOnDrop {
    fn new(handle: tokio::task::JoinHandle<()>) -> Self {
        Self(Some(handle))
    }

    async fn finish(mut self) {
        if let Some(handle) = self.0.take() {
            handle.await.expect("echo task did not panic");
        }
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

async fn run_bounded_sample<F>(group: &str, fut: F) -> Duration
where
    F: std::future::Future<Output = Duration>,
{
    match ::tokio::time::timeout(SAMPLE_DEADLINE, fut).await {
        Ok(elapsed) => elapsed,
        Err(_) => panic!("{group} sample exceeded {SAMPLE_DEADLINE:?}"),
    }
}

async fn timed_two_task_round_trips(
    pair: (DistConnection<TcpStream>, DistConnection<TcpStream>),
    iters: u64,
) -> Duration {
    let (mut client, mut server) = pair;
    let to_server = bench_pid(ACCEPTOR, server.local_creation());
    let to_client = bench_pid(INITIATOR, client.local_creation());
    let payload = Atom::from_latin1(b"ping").expect("payload atom is valid latin-1");
    let total = WARMUP_ROUND_TRIPS as u64 + iters;

    let echo_payload = payload.clone();
    let echo = AbortOnDrop::new(tokio::spawn(async move {
        for _ in 0..total {
            poll_ping(&mut server, &echo_payload).await;
            server
                .send(small_message(&to_client, &echo_payload))
                .await
                .expect("server send");
        }
    }));

    let ping = async |client: &mut DistConnection<TcpStream>| {
        client
            .send(small_message(&to_server, &payload))
            .await
            .expect("client send");
        poll_ping(client, &payload).await;
    };
    for _ in 0..WARMUP_ROUND_TRIPS {
        ping(&mut client).await;
    }
    let start = Instant::now();
    for _ in 0..iters {
        ping(&mut client).await;
    }
    let elapsed = start.elapsed();
    echo.finish().await;
    elapsed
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

    // The anti-pattern, kept for its price tag: `Runtime::block_on` polls the
    // future on the calling thread, which is not a worker and does not own
    // the I/O driver. See ADR 0038.
    group.bench_function("tcp", |b| {
        b.iter_custom(|iters| {
            multi_thread.block_on(run_bounded_sample("dist_rtt", async move {
                timed_round_trips(tcp_dist_pair().await, iters).await
            }))
        });
    });

    // Identical future, identical runtime, reached through `spawn`.
    group.bench_function("tcp_spawned", |b| {
        b.iter_custom(|iters| {
            multi_thread.block_on(async move {
                let task = tokio::spawn(run_bounded_sample("dist_rtt", async move {
                    timed_round_trips(tcp_dist_pair().await, iters).await
                }));
                task.await.expect("driver task did not panic")
            })
        });
    });

    group.bench_function("tcp_two_tasks", |b| {
        b.iter_custom(|iters| {
            multi_thread.block_on(async move {
                let task = tokio::spawn(run_bounded_sample("dist_rtt", async move {
                    timed_two_task_round_trips(tcp_dist_pair().await, iters).await
                }));
                task.await.expect("driver task did not panic")
            })
        });
    });

    group.bench_function("tcp_current_thread", |b| {
        b.iter_custom(|iters| {
            current_thread.block_on(run_bounded_sample("dist_rtt", async move {
                timed_round_trips(tcp_dist_pair().await, iters).await
            }))
        });
    });

    group.bench_function("tcp_current_thread_two_tasks", |b| {
        b.iter_custom(|iters| {
            current_thread.block_on(run_bounded_sample("dist_rtt", async move {
                timed_two_task_round_trips(tcp_dist_pair().await, iters).await
            }))
        });
    });

    group.bench_function("duplex", |b| {
        b.iter_custom(|iters| {
            multi_thread.block_on(run_bounded_sample("dist_rtt", async move {
                timed_round_trips(duplex_dist_pair().await, iters).await
            }))
        });
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// transport_floor
// ---------------------------------------------------------------------------

/// One raw echo round trip against caller-owned scratch.
///
/// The scratch buffer is a parameter so per-row timing loops that prepare
/// it once before the timer (like `blocking_tcp` and `tokio_tcp_tasked`)
/// stay comparable with rows that would otherwise allocate per round trip;
/// the same-task row measures task placement, not allocation.
async fn raw_round_trip(
    client: &mut TcpStream,
    server: &mut TcpStream,
    payload: &[u8],
    scratch: &mut [u8],
) {
    client.write_all(payload).await.expect("client write");
    server.read_exact(scratch).await.expect("server read");
    server.write_all(scratch).await.expect("server echo write");
    client.read_exact(scratch).await.expect("client read");
    black_box(scratch);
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
                stream
                    .set_nodelay(true)
                    .expect("TCP_NODELAY on the benchmark socket");
                stream
            });
            let mut client = std::net::TcpStream::connect(addr).expect("connect blocking");
            client
                .set_nodelay(true)
                .expect("TCP_NODELAY on the benchmark socket");
            let mut server = accept.join().expect("accept thread did not panic");

            // A stalled peer fails the sample at this bound instead of
            // parking the benchmark thread forever.
            for stream in [&mut client, &mut server] {
                stream
                    .set_read_timeout(Some(SAMPLE_DEADLINE))
                    .expect("read timeout on the benchmark socket");
                stream
                    .set_write_timeout(Some(SAMPLE_DEADLINE))
                    .expect("write timeout on the benchmark socket");
            }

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
                let run = async {
                    let (mut client, mut server) = loopback_pair().await;
                    // Scratch is prepared once per sample, outside the timed
                    // region, matching the other rows.
                    let mut scratch = vec![0u8; payload.len()];
                    for _ in 0..WARMUP_ROUND_TRIPS {
                        raw_round_trip(&mut client, &mut server, &payload, &mut scratch).await;
                    }
                    let start = Instant::now();
                    for _ in 0..iters {
                        raw_round_trip(&mut client, &mut server, &payload, &mut scratch).await;
                    }
                    start.elapsed()
                };
                match ::tokio::time::timeout(SAMPLE_DEADLINE, run).await {
                    Ok(elapsed) => elapsed,
                    Err(_) => panic!("transport_floor sample exceeded {SAMPLE_DEADLINE:?}"),
                }
            })
        });
    });

    // Echo side on its own task: a reply that has not landed yet crosses
    // tasks through the reactor. `tasked - tokio_tcp` prices that wakeup;
    // readiness caching can still absorb some turns, so not every round
    // trip transitions the scheduler.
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

                let run = async {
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
                    start.elapsed()
                };
                match ::tokio::time::timeout(SAMPLE_DEADLINE, run).await {
                    Ok(elapsed) => {
                        drop(client);
                        let _ = echo.await;
                        elapsed
                    }
                    Err(_) => {
                        echo.abort();
                        panic!("transport_floor sample exceeded {SAMPLE_DEADLINE:?}")
                    }
                }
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
