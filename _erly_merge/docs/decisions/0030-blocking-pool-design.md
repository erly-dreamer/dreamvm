# 0030: Blocking pool design (adapter waker + thread-per-peer)

Status: Partially implemented (Phase 1 -- waker pilot landed;
        Phase 2 -- pool rebuild + consumer migration -- deferred
        to the trigger in the pool scope doc)
Date: 2026-05-24

## Implementation status (post-pilot amendment)

**Phase 1 (waker pilot, LANDED).** The `Adapter::Waker`
associated type and `AdapterWaker` trait shipped to
`erly-erldist::connection`. Five adapter impls in the
workspace now provide a `waker()`:

- `erly_erldist_blocking::DistConnection` (plaintext blocking)
  uses `erly-erldist-blocking::waker::PipeWaker` over a POSIX
  self-pipe; this is the canonical impl named in the ADR.
- `erly_erldist_tls_blocking::TlsDistConnection` (TLS blocking)
  reuses the same `PipeWaker` shape.
- `erly_otp_harness::mock::MockAdapter` (test harness) ships a
  `MockWaker` -- in-process state mutation, no descriptor
  needed.
- `erly_node_blocking::conn::PeerConn` ships a `PipeWaker`.
- `erly_node_blocking::client_host::NodePeerHandle` ships a
  `NodePeerHandleWaker`.

The last two were not anticipated in the original ADR (which
named three impls); the node-blocking sibling has its own
adapter shapes for the visible-real-node topology and the
client-host teardown path, and both legitimately implement
`Adapter`. The ADR's "every adapter impl updates: blocking,
TLS-blocking, mock harness" line was incomplete; the actual
count is five.

**Phase 2 (pool rebuild + consumer migration, DEFERRED).** The
`erly-dist-pool-blocking::Pool` still ships the tick-loop API
(`tick`, `get`, `get_or_connect`, single-threaded `fan_out`).
The thread-per-peer worker, `with_peer`, the API rebuild
(remove `tick`, add `with_peer` / `fan_out` / `poll_events` /
`shutdown`), the `PeerDownReason::WorkerPanicked` variant
addition, and the downstream consumer migration
(`erly-cluster-fanout`, `erly-cover-blocking`, `erly-anchor`,
possibly `erly-node-blocking`) all remain. The dist-pool scope
doc continues to gate this on its trigger ("before promoting
the blocking pool to `Status: ready`"). `nix` is in the
workspace from the Phase-1 waker work; `crossbeam-channel`
is not yet a dist-pool dep.

## Context

The current `erly-dist-pool` is single-threaded: one tick loop
walks every peer sequentially, with each peer's `attempt_connect`,
`poll_up_peer`, and `maybe_probe_silent_peer` running in the
same thread. For N peers, one slow peer blocks every other
peer's progress. Three pool-level audit findings flagged this:
the connector-blocks-tick finding, the serial-per-peer-poll
finding, and the synchronous-probe finding. All three were
soft-declined with a "parallel-tick reshape" unlock. (The audit
trail uses per-pass-batch IDs that collide across batches; this
ADR references the findings semantically rather than by ID.)

The hand-off-doc design discussion considered four options;
this ADR formalises the chosen direction for the blocking pool
specifically. The async pool (ADR 0028) is a separate concern
served by tokio's M:N scheduler.

The naive blocking-pool answer (thread-per-peer with a tight
`recv_timeout(50ms)` interleave to poll the adapter) fails the
Raspberry Pi efficiency requirement: 100 idle peers would
generate ~2000 wakeups/sec for nothing. The strategy is to
make `poll` itself interruptible from another thread, so
worker threads can block indefinitely in the kernel and wake
only on activity or explicit signal.

## Decision

### The `Adapter` trait gains a `Waker` associated type

`erly-erldist::Adapter` (sans-io) gains:

```rust
pub trait Adapter {
    type Error: std::error::Error + Send + Sync + 'static;

    /// Concrete waker type for this adapter. `Send + Sync + Clone`
    /// so consumers can hand wakers to other threads cheaply.
    type Waker: AdapterWaker + Send + Sync + Clone + 'static;

    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;

    /// Return a handle that interrupts the next (or in-progress) `poll`.
    /// Cheap to call repeatedly; the returned waker is `Clone`.
    fn waker(&self) -> Self::Waker;
}

pub trait AdapterWaker {
    /// Wake the next or in-progress `poll` call on the corresponding
    /// adapter. Idempotent and coalescing (multiple `wake()` calls
    /// produce at most one pipe write between drains). After `wake()`
    /// is called, the next `poll` returns promptly with whatever
    /// events arrived concurrently (possibly empty).
    ///
    /// `wake()` after the adapter has been dropped: silently no-ops
    /// (writes to a closed pipe return `EBADF`, which is swallowed).
    /// The trait does not surface this as an error; callers treat
    /// wakers as cheap, lossy signals.
    fn wake(&self);
}
```

### Waker semantics (contract)

- **Idempotent**: multiple `wake()` calls before a `poll` returns
  coalesce into one pipe write (the pipe drain loops until empty).
  Lost wakeups are not allowed; spurious wakeups are.
- **Level-triggered**: the underlying pipe / eventfd is level-
  triggered (POSIX standard). A `poll` that drains the pipe
  immediately re-arms on the next wake.
- **Drop semantics**: `wake()` on a cloned waker after the
  source adapter is dropped: the underlying write returns a
  POSIX-platform error that the implementation swallows
  silently. Concrete behaviour depends on the implementation:
  - **`eventfd(2)` (Linux fast path)**: the eventfd is a single
    descriptor reference-counted via Arc; while any waker
    clone is alive, the descriptor stays open and writes
    succeed (the eventfd doesn't have a "reader" to close).
    After the last waker is dropped along with the adapter,
    no caller can `wake()` anymore. No EPIPE / SIGPIPE
    possible.
  - **`socketpair(2)` (portable POSIX path)**: a socketpair
    has two endpoints. The adapter holds the read endpoint;
    wakers hold the write endpoint (via Arc<OwnedFd>). When
    the adapter drops, the read endpoint closes. A subsequent
    `wake()` calls `write(2)` on the write endpoint with no
    reader, which would raise SIGPIPE and return EPIPE. To
    avoid the signal, the blocking adapter sets `MSG_NOSIGNAL`
    (via `nix::sys::socket::send` with the flag) instead of
    `write(2)`. The EPIPE error is silently swallowed by the
    waker.
  
  Implementation: prefer `eventfd` on Linux for simplicity;
  use `socketpair` + `MSG_NOSIGNAL` on other POSIX platforms.
  Either way: no panic, no error surface, no SIGPIPE process
  death.

### Why associated type, not `Box<dyn AdapterWaker>`

`Adapter` is consumed generically throughout the workspace
(`-blocking` clients are `XClient<A: Adapter>`;
`erly-dist-pool-blocking::Pool<A: Adapter>`). No `dyn Adapter`
exists in production code today. The associated-type shape
returns the concrete waker type directly (e.g. `PipeWaker`)
without a per-waker heap allocation, which matters in the
pool's hot path.

The `Clone` bound on `type Waker` is what allows the worker
thread, the coordinator, and any consumer code to all hold
independent waker handles by `.clone()`-ing. The concrete
`PipeWaker` implements `Clone` directly via `Arc<OwnedFd>`
sharing of the wakeup-pipe write end -- no `clone_handle()`
method needed.

Consumers who genuinely need erasure (e.g. storing wakers in
a `Vec<Box<dyn AdapterWaker>>` across heterogeneous adapter
types) can box manually:
`let boxed: Box<dyn AdapterWaker + Send + Sync> = Box::new(adapter.waker());`
`AdapterWaker` is object-safe (no associated types, no generic
methods) so this works, at the cost of one allocation per
waker.

### Implementation in `erly-erldist-blocking::DistConnection`

The blocking adapter holds a wakeup descriptor alongside its TCP
socket. On Linux, `eventfd(2)` is the fast path; for portability,
`socketpair(2)` works on all POSIX. The `nix` crate exposes
both.

```rust
pub struct DistConnection {
    socket: TcpStream,
    wakeup_rx: OwnedFd,                  // self-pipe read end
    wakeup_tx: Arc<OwnedFd>,              // self-pipe write end, Arc'd for wakers
    // ... existing state ...
}

impl Adapter for DistConnection {
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, ...> {
        let mut fds = FdSet::new();
        fds.insert(self.socket.as_raw_fd());
        fds.insert(self.wakeup_rx.as_raw_fd());

        let mut timeout_tv = TimeVal::from(timeout);
        nix::sys::select::select(None, Some(&mut fds), None, None, Some(&mut timeout_tv))?;

        if fds.contains(self.wakeup_rx.as_raw_fd()) {
            let mut buf = [0u8; 64];
            // Drain whatever wakeups accumulated; ignore short reads.
            let _ = nix::unistd::read(self.wakeup_rx.as_raw_fd(), &mut buf);
        }

        if fds.contains(self.socket.as_raw_fd()) {
            // Existing decode path runs here.
            return self.drain_socket_events();
        }

        // Timeout or wakeup-only: return empty.
        Ok(Vec::new())
    }

    type Waker = PipeWaker;

    fn waker(&self) -> PipeWaker {
        PipeWaker {
            tx: Arc::clone(&self.wakeup_tx),
        }
    }
}

#[derive(Clone)]
pub struct PipeWaker {
    tx: Arc<OwnedFd>,
}

impl AdapterWaker for PipeWaker {
    fn wake(&self) {
        // Single byte. Idempotent: multiple bytes get drained
        // in one read. Uses MSG_NOSIGNAL so wake-after-adapter-
        // drop returns EPIPE instead of raising SIGPIPE. For
        // an eventfd-based PipeWaker the syscall is `write(2)`
        // and EPIPE is not possible.
        let _ = nix::sys::socket::send(
            self.tx.as_raw_fd(),
            &[1u8],
            nix::sys::socket::MsgFlags::MSG_NOSIGNAL,
        );
    }
}
```

The same shape applies to `erly-erldist-tls-blocking`: TLS
adds rustls-on-blocking-TCP, the wakeup descriptor is
independent of the TLS layer.

### Pool topology: thread-per-peer

`erly-dist-pool-blocking::Pool<A: Adapter + Send + 'static>`
owns:

```rust
struct PeerHandle<A: Adapter> {
    cmd_tx: crossbeam_channel::Sender<PeerCmd<A>>,
    worker: Option<JoinHandle<()>>,
    waker: A::Waker,
    snapshot: PeerSnapshot,
}
```

The `waker` field stores the concrete `A::Waker` (cloneable
via the `Clone` bound on the associated type); no heap
allocation per peer.

For each peer, the pool spawns one worker thread running:

```rust
fn worker_loop<A: Adapter>(
    node: NodeName,
    mut adapter: A,
    rpc: Rpc,
    cmd_rx: crossbeam_channel::Receiver<PeerCmd<A>>,
    events_tx: crossbeam_channel::Sender<WorkerEvent>,
    config: WorkerConfig,
) {
    loop {
        // Block in poll until activity OR coordinator wakes us.
        let events = match adapter.poll(LONG_TIMEOUT) {
            Ok(evs) => evs,
            Err(e) => {
                events_tx.send(WorkerEvent::AdapterError { node: node.clone(), error: format!("{}", e) }).ok();
                // Transition to Reconnecting per policy
                continue;
            }
        };
        for ev in &events {
            rpc.on_event(ev);
        }
        while let Some(out) = rpc.take_outbound() {
            if let Err(e) = adapter.send(out) {
                // emit error event, transition states
            }
        }

        // Drain pending commands non-blocking.
        while let Ok(cmd) = cmd_rx.try_recv() {
            match cmd {
                PeerCmd::WithAdapter(f) => {
                    f(&mut adapter, &mut rpc);  // closure runs here
                }
                PeerCmd::Shutdown => return,
                PeerCmd::ProbeNow => { /* run liveness probe */ }
            }
        }
    }
}
```

When the coordinator wants the worker to handle a command:

1. Coordinator sends on `cmd_tx`.
2. Coordinator calls `peer_handle.waker.wake()` to interrupt the
   in-flight `poll`.
3. `poll` returns promptly with whatever events arrived; worker
   drains the `cmd_rx`.

Latency from `with_peer` call to closure execution: one channel
send + one pipe write + kernel scheduler wakeup. Single-digit
microseconds typical.

### Public API

```rust
impl<A: Adapter + Send + 'static> Pool<A> {
    pub fn with_connector<F>(config: PoolConfig, connector: F) -> Self
    where F: Fn(&NodeName) -> Result<A, ConnectError> + Send + Sync + 'static
    { ... }

    pub fn add_peer(&mut self, node: NodeName) { ... }
    pub fn remove_peer(&mut self, node: &NodeName) { ... }

    /// Run `f` on the named peer's adapter on the worker thread.
    /// Blocks the caller until the worker completes `f`. Returns
    /// the closure's result.
    pub fn with_peer<F, R>(&self, node: &NodeName, f: F) -> Result<R, PoolError>
    where F: FnOnce(&mut A, &mut Rpc) -> R + Send + 'static,
          R: Send + 'static
    { ... }

    /// Run `op` against every healthy peer in parallel. Each
    /// worker runs `op` on its adapter; the caller collects
    /// results with `per_peer_timeout` as the per-peer budget.
    pub fn fan_out<F, R>(&self, op: F, per_peer_timeout: Duration)
        -> FanOutResult<R>
    where F: Fn(&mut A, &mut Rpc) -> R + Send + Sync + Clone + 'static,
          R: Send + 'static
    { ... }

    /// Drain the pool's lifecycle event queue.
    pub fn poll_events(&mut self, timeout: Duration) -> Vec<PoolEvent> { ... }
}
```

The `tick` method is removed. In the existing single-threaded
pool, `tick(timeout)` was the consumer-driven heartbeat that
walked every peer's state machine in turn; the consumer was
implicitly responsible for calling it often enough to keep the
pool responsive. With thread-per-peer, each worker self-drives:
it blocks in `adapter.poll(LONG_TIMEOUT)`, wakes on I/O or on
`waker.wake()`, processes events, drains commands, and loops.
There is no longer a tick to drive, so the method is removed.

Consumers who previously relied on `tick`'s return value
(`Vec<PoolEvent>`) call `poll_events(timeout)` instead, which
drains the pool's lifecycle event channel. This is a strictly
better separation: lifecycle events are observable on demand;
the worker progress is decoupled from the consumer's loop.

### Reply routing in `with_peer`

The closure's return type needs to flow back to the caller. The
canonical pattern is a per-call `crossbeam_channel::bounded(1)`
reply channel:

```rust
pub fn with_peer<F, R>(&self, node: &NodeName, f: F) -> Result<R, PoolError>
where F: FnOnce(&mut A, &mut Rpc) -> R + Send + 'static,
      R: Send + 'static
{
    let handle = self.peers.get(node).ok_or(PoolError::NoSuchPeer)?;
    let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
    let cmd = PeerCmd::WithAdapter(Box::new(move |a, rpc| {
        let r = f(a, rpc);
        let _ = reply_tx.send(r);
    }));
    handle.cmd_tx.send(cmd).map_err(|_| PoolError::WorkerGone)?;
    handle.waker.wake();
    reply_rx.recv().map_err(|_| PoolError::WorkerGone)
}
```

Note the closure takes both `&mut A` and `&mut Rpc`. This is
deliberate: most `-blocking` clients want to drive a typed RPC
round-trip using `erly_rpc_blocking::drive(adapter, rpc, ...)`,
which requires both. The pool's `with_peer` exposes the seam
naturally.

### Closes the pool-level audit findings

- **Connector-blocks-tick**: connector runs on the worker
  thread during the initial `Connecting` state. A slow
  connector blocks only that peer's startup; the pool keeps
  moving across other peers.
- **Serial-per-peer-poll**: per-peer polls happen on per-peer
  threads. Genuinely parallel.
- **Synchronous-probe-blocks-tick**: probes run on the worker
  thread between adapter polls. Local to that peer.

All three pool-level findings flip from "soft-declined,
awaiting parallel-tick reshape" to "resolved by ADR 0030."
Note: downstream consumers (e.g. `erly-cluster-fanout`) that
drive their own loops may have their own instances of similar
patterns; this ADR closes the pool-tier findings specifically.

### Worker lifecycle

- **Spawn**: `add_peer` creates the cmd channel, captures the
  adapter's waker, spawns the worker. Worker starts in
  `Connecting` state, runs the connector. On Ok -> emit
  `PeerUp`, transition to `Up`. On Err -> Reconnecting per
  policy.
- **Shutdown**: `remove_peer` sends `PeerCmd::Shutdown`, calls
  `waker.wake()`, joins. `Drop` on `Pool` does this for every
  peer.
- **Panic**: a worker panic = worker exits silently. Coordinator
  detects via `cmd_tx.send(...)` returning `Err`. Pool emits
  `PeerDown { reason: WorkerPanicked }`. A new `PeerDownReason`
  variant captures this.
- **Disconnect**: worker's `adapter.poll` returns `DistEvent::Closed`,
  `Rpc::on_disconnect` runs, worker transitions to
  Reconnecting/Failed per `PoolConfig::reconnect`, lifecycle
  event emitted.

### Initiator-only

`erly-dist-pool-blocking` is initiator-only: it manages
outbound connections to peers. Inbound connections (the
visible-real-node topology) are owned by `erly-node-blocking`'s
listener. The two tiers do not overlap; a consumer building a
cluster member uses the Node (which has its own per-peer
connection management), not the Pool. The Pool serves the
"talk to N peers" use case; the Node serves the "be a peer"
use case.

### Platform support

The waker uses POSIX primitives (`socketpair(2)`, `eventfd(2)`,
`select(2)`) via `nix`. Works on Linux, macOS, FreeBSD, and
illumos. **Windows is out-of-domain** for the blocking
adapter tier. Tokio's Windows support is intact at the
async-pool tier; consumers needing Windows deployment use
`erly-dist-pool-tokio`. This is a principled non-goal: the
target audience (BEAM ecosystem, server-class deployments) is
overwhelmingly POSIX, and retrofitting Windows-IOCP into the
blocking adapter is engineering work without a surfacing
consumer profile.

### `select(2)` and FD_SETSIZE

Each worker thread runs `select(2)` over exactly two file
descriptors: its socket and its wakeup pipe. POSIX's
`FD_SETSIZE` (typically 1024 on glibc Linux) is not a
constraint at two FDs per worker.

If a future variant ever wanted to multiplex many peers per
worker (the "Multiplexed" tokio layout has no analogue on the
blocking side today), `select(2)` would need replacing with
`poll(2)` or `kqueue(2)` / `epoll(2)`. Not on the roadmap;
the blocking pool's audience is medium-N (~1-2K peers) and
thread-per-peer is the right answer for that scale.

### Performance budget (initial; refines under benchmarks)

- Idle pool: ~0 userspace CPU. Worker threads parked in
  `select(2)` at kernel level.
- Per-`with_peer` latency: single-digit microseconds (channel
  send + pipe write + kernel scheduler wakeup). The actual
  blocking work is the consumer's closure.
- Fan-out of N peers: max(per-peer-latency for the slowest peer);
  earlier peers' results arrive sooner.
- Memory per peer: ~8KB thread stack + small per-peer state
  structs. ~10MB for 1K peers.
- Thread count: linear in peers. Scales comfortably to ~1-2K
  peers on a standard server; ~200-500 on a Raspberry Pi
  (subject to ulimit).

For consumers needing >1K peers, the tokio pool is the right
answer.

## Consequences

- `erly-erldist::Adapter` trait gains `waker()` method. Every
  adapter impl updates: blocking, TLS-blocking, mock harness.
  ~30-50 lines per impl.
- `nix` joins the workspace as a blocking-adapter dep. Already
  a standard POSIX shim; no concern.
- `crossbeam-channel` joins the workspace as a blocking-pool
  dep. Already widely used.
- `erly-dist-pool` is renamed to `erly-dist-pool-blocking`
  and rebuilt around the new internals. The API is
  redesigned (no `tick`; `with_peer` instead of `get` /
  `get_or_connect`).
- The `BlockingClient<A, E>` shape in `erly-rpc-blocking`
  (renamed from `LiveClient` in `erly-rpc-live` per ADR
  0032) is updated so its `connect` + `run_rpc` methods are
  amenable to being called inside a worker thread's
  `with_peer` closure (which they already are, modulo Send
  bounds on the wrapper error type -- confirm during the
  buildout).
- The three pool-level audit findings (connector-blocks-tick,
  serial-per-peer-poll, synchronous-probe-blocks-tick) resolve
  with this ADR.

## Alternatives considered

- **`thread::scope` per `tick` call**: simpler but still has the
  connector-blocks-pool problem (the connector runs on the
  coordinator thread, not the per-peer thread). Discarded.
- **Non-blocking adapter trait + single-thread epoll
  multiplexing**: too invasive at the adapter tier. Every
  adapter has to handle WantRead / WantWrite semantics; rustls
  handshake becomes substantially more complex. The blocking
  pool's audience is medium-N consumers for whom thread-per-
  peer is plenty.
- **Two threads per peer (cmd thread + poll thread + Mutex)**:
  doubles thread count, adds a per-peer lock. No advantage
  over the waker-based single-thread-per-peer design.
- **`mio` integration in the blocking adapter**: rejected. The
  blocking adapter is a *blocking* adapter; using `mio` would
  blur the line. Tokio is the right answer for readiness-based
  multiplexing; the blocking adapter sticks to `select(2)` +
  pipe.

## References

- ADR 0002 (sans-io foundation and protocol) -- `waker()` method
  added at the protocol-tier `Adapter` trait is type-only;
  implementor pulls in `nix`. ADR 0002 is preserved.
- ADR 0028 (async runtime strategy) -- establishes the
  blocking + tokio pair.
- ADR 0029 (capability triplet) -- the `-blocking` clients use
  this pool.
- `docs/crates/erly-dist-pool.md` -- replaced by
  `docs/crates/erly-dist-pool-blocking.md` reflecting this
  ADR.
- `docs/design/06-concurrency-direction.md` -- master strategy.
- The three pool-level audit findings (connector-blocks-tick,
  serial-per-peer-poll, synchronous-probe-blocks-tick) -- closed
  by this ADR.
