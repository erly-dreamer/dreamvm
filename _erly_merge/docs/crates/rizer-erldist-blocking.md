# rizer-erldist-blocking

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-symbols`,
`rizer-erldist`, `rizer-epmd-blocking`)

## What this crate is

The synchronous TCP I/O adapter for `rizer-erldist`. Drives
the sans-io `Handshake` and `Connection` state machines over
`std::net::TcpStream`, owning the socket lifetime, the 4-byte
length-prefix framing buffer, the keepalive (tick) timer, and
write coalescing. No runtime, no async, no third-party socket
abstractions.

This is the larger of the two blocking adapters. Together with
`rizer-epmd-blocking` (phase 4 item 17) it forms the sync I/O
surface that `rizer-explorer` (phase 5) will reach for. A node
that wants to RPC into a real BEAM cluster wires
`rizer-epmd-blocking::port_please` into `rizer-erldist-blocking::
connect`, then drives `rizer-rpc` over the resulting
`DistConnection`.

Reference: `lib/kernel/src/dist_util.erl` (the OTP handshake
and tick driver; our adapter mirrors its outbound `do_setup`
and inbound `do_accept` flow plus the `con_loop` keepalive
machinery), `erts/emulator/beam/dist.h` for the canonical
`DFLAG_*` table, and `erts/doc/guides/erl_dist_protocol.md`
for the wire-protocol spec. Default `net_ticktime` is 60
seconds (`kernel.app.src` default); default `tick_intensity`
is 4 (so a tick fires every 15 s by default).

Per ADR 0016 (adapter-crate oracle carve-out), the discipline
is *scope-doc -> skeleton -> implementation -> integration
test against a real OTP node*. The wire-format oracle lives
one layer down in `rizer-erldist`; the adapter's job is only
to drive bytes through it.

## Scope

A `DistConnection` value that owns the post-handshake `TcpStream`
plus the `Connection` state machine, a `connect` initiator
function that performs the EPMD lookup, TCP connect, and
handshake exchange in one call, and a small `TickConfig` for
keepalive parameters. Acceptor (inbound) flow is **out of
scope** for v0.1 -- see the Out-of-scope section.

### Entry points

```text
pub fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection, DistBlockingError>;

pub struct DistConnection { /* opaque */ }

impl DistConnection {
    pub fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError>;
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError>;
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn close(self) -> Result<(), DistBlockingError>;
    pub fn into_inner(self) -> (TcpStream, Connection);
}

impl Drop for DistConnection { /* graceful shutdown */ }

// Canonical impl of the sans-io `Adapter` trait (defined in
// `rizer-erldist`) over `std::net::TcpStream`. Consumers naming
// the trait pull it from `rizer-erldist` (or via this crate's
// re-export); the impl ships here next to the type.
impl rizer_erldist::Adapter for DistConnection {
    type Error = DistBlockingError;
    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError>;
}
```

`HandshakeIdentity`, `DistMessage`, `DistEvent`, `Connection`,
`PeerInfo`, `DFlags`, and `Adapter` are re-exported from
`rizer-erldist`. The adapter adds no new wire types; it
converts bytes <-> typed values purely by delegating to the
state machine.

`DistConnection::poll` honours the `Adapter` trait's closure
contract: at the first detection of peer EOF, missed-tick
timeout, socket I/O error, or post-handshake decode failure,
it emits `DistEvent::Closed` once before returning the
canonical `Err(...)` on subsequent calls. See the
`Adapter` doc-comment in `rizer-erldist` for the full
contract.

### `connect` -- initiator flow

A single call performs the full setup:

1. **EPMD port lookup.** Calls
   `rizer_epmd_blocking::port_please(peer.name(), peer.host(),
   options.epmd)` to fetch the peer's distribution port. If
   the peer is not registered, returns
   `DistBlockingError::PeerNotRegistered { name }`. If the
   `port_please` itself errors (DNS, EPMD down), the error
   surfaces as `DistBlockingError::EpmdLookup { source }`.
2. **TCP connect.** Connects to `(peer_host, peer_port)`
   using `options.connect_timeout`. Address-family
   selection mirrors the EPMD adapter's
   (`AddressFamily::V4 | V6 | Auto`).
3. **Handshake.** Constructs the initiator `Handshake`,
   feeds bytes back and forth in a tight loop until
   `HandshakeEvent::HandshakeComplete` or a fault event is
   emitted. Faults convert to typed errors:
   - `HandshakeEvent::AuthFailed { stage }` ->
     `DistBlockingError::AuthFailed { stage }`.
   - `HandshakeEvent::UnsupportedVersion { peer_supports }` ->
     `DistBlockingError::PeerVersionTooOld { peer_supports }`.
   - `HandshakeEvent::MissingMandatoryFlag { flag }` ->
     `DistBlockingError::MissingMandatoryFlag { flag }`.
   - `HandshakeEvent::Closed { reason }` ->
     `DistBlockingError::ClosedDuringHandshake { reason }`.
4. **Promote.** Calls `Handshake::into_connection` to get the
   post-handshake `Connection`. Wraps the `TcpStream` plus
   `Connection` in a `DistConnection`. Resets the socket's
   read/write timeouts to match `options.tick.poll_interval`
   (a small value, since `poll` does timed reads internally).

The handshake exchange uses 16-bit length-prefix framing per
`erl_dist_protocol.md`; the `Handshake::feed_bytes` call
consumes that framing internally, so the adapter just reads a
chunk and feeds it through. Read chunks are bounded
(`max(64, peek_size)` bytes per syscall; the buffer reuses).

### `DistConnection::send`

Encodes `msg` via `Connection::send`, queues the resulting
bytes in an internal write buffer, and *attempts* to flush
them to the socket immediately. If the socket would block on
write (write timeout fires), the bytes stay queued and
`send` returns `Ok(())` -- the bytes will flush on the next
`poll` call.

The internal write buffer is bounded by
`options.tick.max_pending_writes_bytes` (default 16 MiB).
Exceeding it returns
`DistBlockingError::WriteBufferFull { pending_bytes }`. This
prevents an unconstrained queue when a peer slows down.

### `DistConnection::poll`

Drives the connection for up to `timeout`. In one call it:

1. Flushes any queued write bytes (best-effort; partial
   writes stay queued).
2. Sends a tick frame if the tick deadline has elapsed.
3. Reads available bytes from the socket (with an inner read
   timeout `min(remaining_user_timeout,
   options.tick.poll_interval)`).
4. Feeds read bytes through `Connection::feed_bytes`,
   accumulating events.
5. Loops until `timeout` has elapsed *or* at least one
   event has been emitted, whichever comes first.

`poll` returns `Ok(Vec<DistEvent>)` -- possibly empty if the
timeout elapsed without an event. The bytes-iterator-vs-Vec
question (`rizer-erldist` open question 4) is resolved here:
v0.1 returns `Vec`; the iterator shape lands when profiling
shows the per-call allocation cost matters.

The tick deadline tracking owns two timestamps:
- `last_write_at: Instant` -- bumped on every successful
  flush of non-tick bytes. If
  `now - last_write_at >= tick_interval` and no other writes
  are pending, send a tick frame and bump.
- `last_read_at: Instant` -- bumped on every successful
  decoded inbound event (or tick). If
  `now - last_read_at > net_ticktime` (default 60 s), the
  peer is considered dead. `poll` emits a synthetic
  `DistEvent::PeerNotResponding` (a new event variant
  added by this adapter? *no* -- see Open question 1: we
  return `Err(DistBlockingError::PeerNotResponding)` to keep
  the state-machine event surface unmodified).

`tick_interval = options.tick.net_ticktime /
options.tick.tick_intensity` (default 60s / 4 = 15s),
matching `dist_util.erl`'s formula.

### `DistConnection::close`

Cleanly closes the connection. Sends any queued writes,
waits for the peer's close (briefly), shuts down the socket.
Returns `Err` if the flush or shutdown errors. The `Drop`
impl calls `close` and ignores the result -- best-effort.

### `DistConnection::into_inner`

Surrenders the live `TcpStream` and `Connection` to the
caller. After this call the `DistConnection` is gone; the
caller is responsible for further reads / writes / ticks.
Documented as a footgun in the rustdoc; useful for consumers
that want to weave the connection into an event loop.

### `ConnectOptions`

```text
pub struct ConnectOptions {
    pub epmd: rizer_epmd_blocking::ConnectOptions, // for the EPMD port_please
    pub connect_timeout: Duration,                 // default 10 s
    pub address_family: AddressFamily,             // default Auto
    pub address: Option<IpAddr>,                   // skip DNS for the peer node
    pub tick: TickConfig,
}

pub struct TickConfig {
    pub net_ticktime: Duration,            // default 60 s
    pub tick_intensity: u32,               // default 4 (so tick every 15 s)
    pub poll_interval: Duration,           // default 1 s (inner-read timeout cap)
    pub max_pending_writes_bytes: usize,   // default 16 MiB
}
```

`AddressFamily` is re-exported from `rizer-epmd-blocking`.
`address` is the peer's IP if pre-resolved (skips DNS).
`epmd` is passed through to the EPMD lookup; consumers
typically use `rizer_epmd_blocking::ConnectOptions::default()`
or `from_env()`.

`net_ticktime` and `tick_intensity` mirror OTP's
`net_kernel`'s configuration; the defaults match the OTP
defaults. `tick_intensity` must be in `4..=1000` per
`dist_util.erl`'s spec; values outside the range surface as
`DistBlockingError::InvalidTickConfig` from `connect`.

### `DistBlockingError`

Wraps `rizer-erldist::DistError` and `rizer-epmd-blocking::
EpmdBlockingError` for the upstream errors, plus its own I/O
and lifecycle variants. No `panic!` on user input; no
`unwrap` outside tests.

```text
pub enum DistBlockingError {
    EpmdLookup { source: rizer_epmd_blocking::EpmdBlockingError },
    PeerNotRegistered { name: String },
    Resolve { host: String, source: io::Error },
    NoAddress { host: String, family: AddressFamily },
    Connect { addr: SocketAddr, source: io::Error },
    Write { source: io::Error },
    Read { source: io::Error },
    Timeout { stage: TimeoutStage },
    ClosedDuringHandshake { reason: rizer_erldist::CloseReason },
    AuthFailed { stage: rizer_erldist::AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlag { flag: rizer_erldist::DFlag },
    DecodeAfterHandshake { source: rizer_erldist::DistError },
    WriteBufferFull { pending_bytes: usize },
    PeerNotResponding,
    InvalidTickConfig { reason: &'static str },
    Closed,
}
```

`TimeoutStage` extends the EPMD adapter's three-variant enum
with handshake stages where useful (e.g. `HandshakeRead`).
Distinct enums per crate keep the crate-boundary clean; the
shared shape is a small `enum` with five variants
(`Connect`, `Write`, `Read`, `HandshakeWrite`,
`HandshakeRead`).

`PeerNotResponding` fires when the deadline at
`last_read_at + net_ticktime` is exceeded. The adapter does
*not* emit it as a `DistEvent` because that would require
extending the state machine's event enum; surfacing it as a
typed error from `poll` keeps the state-machine surface
unchanged.

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Async runtimes.** `tokio`, `async-std`, `mio`, `socket2`
  are banned. A `rizer-erldist-tokio` adapter crate is a
  focused crate with clear shape and purpose; per ADR 0003
  it ships when its scope doc is nailed down, not on
  consumer demand. This crate stays std-only.
- **TLS.** OTP supports TLS dist via `inet_tls_dist` plus
  the `ssl` app. That is a different protocol family
  layered over TCP, not a variant of this one. A
  `rizer-erldist-tls-blocking` (or a feature on this crate
  that adds `rustls`) is a sibling adapter; out of scope
  here so v0.1 stays focused.
- **Reconnection / retry policy.** A connection is a
  `Result`; the consumer decides whether to reconnect.
  Hardcoding policy here would force it on every consumer.
- **Cluster membership / node monitoring fanout.**
  "Subscribe to nodes joining and leaving" is `rizer-cluster`
  (phase 5) territory built atop multiple `DistConnection`s.
- **Salsa, async, logging.** Sans-io is the rule for
  protocol crates; adapter crates own the I/O but do not
  log.
- **DoS hardening.** Per stewardship trust model, protocol
  crates trust authenticated peers (cookie-based) for the
  protocol's claims about identity and framing. We bound
  frame sizes via the state machine's caps; we do not
  harden against attacker-tuned dist impersonators.

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **Acceptor (inbound) flow.** Tool-builder test: a tool
  that presents itself as a node in the cluster needs to
  accept inbound dist connections. Engineering reason for
  deferral: the acceptor handshake requires probe-side
  fixture capture of a real OTP initiator's wire bytes (so
  the unit-test harness can replay them); that capture
  does not yet exist. The validation app `rizer-explorer`
  in phase 5 is initiator-only, so the v0.1 surface is
  sufficient to unblock phase 5. The acceptor lands when
  the fixture captures are done -- likely concurrently
  with phase-5 work that needs it.
- **TLS dist (`inet_tls_dist`-equivalent).** Tool-builder
  test: a tool connecting to a hardened production cluster
  needs TLS. Engineering reason for deferral: TLS adds
  `rustls` plus certificate-handling design (which roots
  to trust, mTLS or one-way, SNI), and the API shape
  (feature flag here vs sibling crate vs cargo
  `[features]`) is not yet decided. v0.1 is plaintext-only.
  Lands as either a feature on this crate or a sibling
  crate (`rizer-erldist-tls-blocking`); decided when
  designed.
- **Round-trip property tests.** The committed
  `rizer-erldist` oracle plus this adapter's integration
  test against a real OTP node pin the wire shapes;
  proptest-shaped randomised generation of `DistMessage`
  values would add coverage but is concrete work that lands
  when a regression escapes the curated coverage.
- **Connection pooling for repeat RPC.** Tool-builder test:
  a tool issuing thousands of RPCs to the same node could
  benefit from reusing a connection. Engineering reason
  for deferral: the v0.1 `DistConnection` already supports
  many RPCs over one connection -- pooling is what
  `rizer-cluster` would build atop the adapter, not a
  primitive the adapter itself provides.

## Definition of done for v0.1

- The `connect` entry point, `DistConnection` (with
  `send`, `poll`, `peer`, `negotiated_flags`, `close`,
  `into_inner`, `Drop`), `ConnectOptions`, `TickConfig`,
  and `DistBlockingError` implemented per the surface
  above. No `unsafe`, no `panic!` on user input, no
  `unwrap` in non-test code.
- `connect` performs EPMD lookup via
  `rizer-epmd-blocking::port_please`, TCP connect, and
  the full initiator handshake, returning a fully
  established `DistConnection` ready for `send` / `poll`.
- Tick keepalive: `poll` sends a tick frame when
  `now - last_write_at >= tick_interval`. Dead-peer
  detection: `poll` returns
  `Err(DistBlockingError::PeerNotResponding)` when
  `now - last_read_at > net_ticktime`.
- Write coalescing: bytes from `Connection::send` queue
  in an internal buffer; `poll` flushes opportunistically.
  The buffer is bounded by
  `TickConfig::max_pending_writes_bytes`; overflow
  surfaces as `WriteBufferFull`.
- `Drop` calls `close`; errors are swallowed.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `rizer-symbols`, `rizer-erldist`,
  `rizer-epmd-blocking`). All five gates green:
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Real-OTP integration test at
  `crates/rizer-erldist-blocking/tests/realotp.rs`:
  `#[ignore]`-gated; starts a real `epmd` daemon plus a
  full OTP node, performs `connect`, sends a `RegSend`
  to `rex` (a minimal `rpc:call`-shaped envelope),
  receives the reply, asserts shape. The test owns the
  daemon and node lifecycles via RAII guards. The
  integration test is the live differential per ADR 0016
  (adapter-crate oracle carve-out).
- Unit tests against an in-process scripted-dist harness
  (a `TcpListener` thread that emits canonical
  handshake bytes captured from a real OTP node, pins
  read/write expectations, and replays the
  post-handshake message stream). Coverage:
  - Successful initiator handshake.
  - EPMD `port_please` returning `NotFound` ->
    `PeerNotRegistered`.
  - TCP connect failure ->
    `Connect { source: ConnectionRefused }`.
  - Bad cookie -> `AuthFailed { stage:
    ChallengeAck }`.
  - Peer drops mid-handshake ->
    `ClosedDuringHandshake { reason: Eof }`.
  - Peer with `DFLAG_DIST_HDR_ATOM_CACHE` set ->
    handshake completes (the flag is rejectable,
    masked out via `peer & local`).
  - Tick fires after the configured interval (using a
    mocked `Instant`-source via a small trait or a
    short tick interval in the test).
  - Dead-peer detection: peer stops sending; after
    `net_ticktime` the `poll` returns
    `PeerNotResponding`.
  - `WriteBufferFull` when the harness pauses reads
    and the consumer keeps queueing.
  - `close` flushes pending writes and shuts down
    cleanly.
  - `Drop` shuts down without panicking on a connection
    whose peer already closed.
- Per-`DistBlockingError` variant unit test asserting
  the specific typed error fires for the constructed
  scenario.
- Scope-doc Status set to `ready` (Release: v0.1) and
  the per-crate at-a-glance row in `02-roadmap.md`
  flipped to `ready (v0.1)`.

## Performance budget

- Workload split, mirroring `rizer-erldist`'s:
  - **Cold path.** `connect`. One per peer; the budget
    is dominated by the round-trip latency of the EPMD
    lookup plus the handshake's five wire messages.
    Sub-second on a LAN.
  - **Warm path.** `send` plus `poll` for steady-state
    RPC traffic. Per-message overhead is bounded by the
    state-machine's encode/decode cost (5 microseconds
    per `Send` carrying 100 bytes per the
    `rizer-erldist` budget) plus the syscall pair
    (write + read).
- **Allocation.** Read buffer is reused across `poll`
  calls. Write buffer reused across `send` calls. The
  `Vec<DistEvent>` returned by `poll` is fresh per call
  -- the iterator-return shape lands when profiling
  shows it matters (`rizer-erldist` Open Q4).
- **Benchmarks.** Deferred for v0.1, matching the
  format-crate and protocol-crate pattern. Lands
  alongside `rizer-explorer`'s phase-5 workload.
  Criterion target at
  `crates/rizer-erldist-blocking/benches/throughput.rs`
  with three input sizes: a single small `RegSend`, a
  thousand small `RegSend`s in a tight loop (warm-path
  steady state), and one large-`Term` `RegSend`
  (allocation pressure).

## Test strategy

- **Unit tests against an in-process scripted-dist
  harness.** A `tests/test_dist.rs` helper module spawns
  a `TcpListener` in a thread and replays canonical
  handshake bytes for the curated scenarios. The
  canonical bytes come from real OTP captures committed
  under `tests/fixtures/handshake/` (one fixture per
  scenario). The harness is *not* a re-implementation of
  the dist protocol; it is a per-test scripted
  byte-emitter following a wire-bytes recipe.
- **Per-error unit tests.** One test per
  `DistBlockingError` variant. EPMD-side errors are
  exercised by pointing the EPMD `ConnectOptions` at a
  closed port; dist-side errors by feeding the harness
  malformed bytes; lifecycle errors by manipulating the
  harness timing.
- **Real-OTP integration test (ADR 0016 adapter
  posture).** `tests/realotp.rs` -- `#[ignore]` by
  default. Starts a real `epmd` daemon plus a real OTP
  node, performs `connect`, runs an
  `rpc:call`-equivalent `RegSend` round-trip, verifies
  the reply matches. The test owns both processes via
  RAII; pins the load-bearing live-differential
  behaviour. Combined with `phase 4 item 21`'s
  cross-adapter test (this scope doc declares the
  per-crate test; the cross-adapter integration is its
  own deliverable).
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), adapters do not commit oracle TOMLs -- the
  wire-format oracle lives in `rizer-erldist`. The
  integration test is the live differential.

## Runtime stance

`std::net` only. No async, no `tokio` /
`async-std` / `mio` / `socket2`. No salsa, no logging.
`Send + 'static` value types where useful;
`DistConnection` is `Send` (so the consumer can move it
between threads if they wish) but not `Sync` (concurrent
calls to `send` and `poll` from two threads would race
on the internal buffer; consumers needing that wrap with
their own `Mutex`).

The adapter does **not** spawn threads internally. The
consumer drives the connection via `poll` from whichever
thread they prefer -- typically the consumer's main
event loop or a dedicated reader thread. This matches
the "blocking adapter" expectation: the consumer owns
the threading model.

## Open questions

These are deferred design decisions, each with a
concrete trigger for revisiting. Resolved questions are
removed rather than kept for history.

1. **`DistEvent::PeerNotResponding` vs typed error.**
   v0.1 returns `Err(DistBlockingError::PeerNotResponding)`
   from `poll` because adding a synthetic event variant
   to `rizer-erldist::DistEvent` would mean the state
   machine's event enum carries a shape the state
   machine itself cannot produce. Trigger: a future
   consumer wants to surface the dead-peer condition
   alongside other events without breaking out of the
   `poll` loop -- at which point we add a
   `DistConnectionEvent` wrapper enum in this crate that
   carries both `Inner(DistEvent)` and `PeerNotResponding`.
   The current shape works for the validation app.
2. **Iterator-return for `poll`.** v0.1 returns
   `Vec<DistEvent>`. Resolves `rizer-erldist` Open Q4 in
   the affirmative for v0.1 (Vec). Trigger: warm-path
   benchmark shows the per-call allocation cost matters.
3. **Pluggable timer source.** v0.1 uses `Instant::now()`
   directly. Tests that exercise the tick timer have to
   use small `tick_intensity` and short timeouts. A
   future `Clock` trait would let tests inject a mock
   timer. Trigger: test flakiness on slow CI hosts or a
   need to test the tick logic deterministically.
4. **Acceptor (inbound) flow.** Deferred. See Out of
   scope / Deferred. Trigger: phase-5 work that needs a
   tool to receive inbound dist connections.
5. **Connection introspection (statistics).** v0.1
   exposes no counters (bytes-sent, bytes-received,
   ticks-sent, last-event-at). A future
   `DistConnection::stats() -> DistConnectionStats`
   surface would help long-running consumers diagnose
   slowdowns. Trigger: `rizer-explorer` or
   `rizer-cluster` surfaces the need.
6. **TLS via feature flag vs sibling crate.** Deferred.
   See Out of scope / Deferred. Trigger: a consumer
   needs to talk to a TLS-dist cluster.

## Notes on design choices

Four load-bearing decisions, surfaced because the
alternatives are tempting:

- **Single-threaded `poll`-driven adapter, not a
  background-thread + channels shape.** A thread that
  reads + writes + ticks behind an `mpsc::Receiver` is
  ergonomic for some consumers, but it forces a
  threading model on every consumer (one thread per
  connection minimum) and adds shutdown / panic-handling
  complexity that does not earn its keep at this layer.
  The `poll(timeout)` shape is what `quinn`, `h2`, and
  `rustls`'s sync wrappers use; consumers that want a
  thread wrap the loop themselves in 5 lines. Mirrors
  OTP's gen_server-per-connection loop philosophically
  (the gen_server *is* a thread; the consumer wrapping
  this adapter in a thread is the same shape).
- **`connect` does the EPMD lookup automatically.** A
  variant `connect_to_addr(local, peer_addr, cookie,
  options)` that skips EPMD is tempting (some consumers
  know the port a priori). v0.1 omits it because the
  EPMD lookup is the standard path and a one-line wrap
  is straightforward when needed (`port_please` ->
  build `peer_addr` -> connect). Lands as an additive
  variant if a consumer surfaces.
- **`DistConnection: !Sync`.** Permitting concurrent
  `send` + `poll` from different threads would require
  a `Mutex` around the internal buffer plus a
  re-thinking of `poll`'s coalescing semantics. v0.1
  declines; consumers wanting that shape wrap with a
  `Mutex<DistConnection>` or build a thread-per-connection
  shim. The complexity savings here are real.
- **Tick configuration via `TickConfig` struct, not
  individual builders.** Mirrors `ConnectOptions` style;
  consumers set fields directly. The defaults match
  OTP's defaults so the typical caller writes
  `TickConfig::default()` and never touches the fields.

## Notes on shape

The public API is designed against
`lib/kernel/src/dist_util.erl` as the canonical
reference, specifically:
- `do_setup` / `setup` / `do_connect` (initiator flow),
- `setup_timer` / `con_loop` (tick keepalive),
- `f_send` / `f_recv` (read/write framing helpers),
- the `#tick{}` record (tick state machine).

The typed `DistConnection`, `ConnectOptions`,
`TickConfig`, and `DistBlockingError` are this crate's
choices; the lifecycle contracts (sub-second handshake,
60-second `net_ticktime`, 4-deep `tick_intensity`) are
verbatim from the OTP defaults.

The cross-adapter integration test (phase 4 item 21)
is the place where this crate, `rizer-epmd-blocking`,
and `rizer-rpc` are wired together against a real OTP
node end-to-end. That test lives outside this crate's
`tests/` directory because it spans multiple crates;
its precise location is decided in phase 4 item 21's
deliverable.
