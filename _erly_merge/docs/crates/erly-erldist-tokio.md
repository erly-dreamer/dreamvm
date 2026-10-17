# erly-erldist-tokio

Status: ready
Release: v0.1
Layer: 5
Peer-OTP: 26.0+ (the default supported peer range)

## What this crate is

Tokio implementation of the `AsyncAdapter` trait for the
Erlang distribution protocol. Drives the sans-io `Connection` /
`Handshake` state machines from `erly-erldist` over any stream
implementing `AsyncRead + AsyncWrite + Unpin + Send`. Plain TCP
(`S = tokio::net::TcpStream`) is the default instantiation; a
non-TCP stream (an in-memory duplex pipe, a fault-injecting or
recording wrapper, a future QUIC stream) is interchangeable as
`S`. Consumed by `erly-rpc-tokio`, `erly-dist-pool-tokio`,
`erly-node-tokio`, and the `erly-X-tokio` capability clients.

Sibling of `erly-erldist-blocking`. Both implement adapters over
the same sans-io `erly-erldist` codec; they differ only in the
I/O driver.

## Scope

### Public surface

```rust
// Re-exports from erly-erldist.
pub use erly_erldist::{
    AcceptCookieFuture, AcceptCookieResolver, AsyncAdapter, AtomCacheStats, AuthStage, CloseReason, Connection,
    DFlag, DFlags, DistError, DistEvent, DistMessage, EnqueueError,
    HandshakeIdentity, HandshakeRole, LocalAsyncAdapter, MonitorTarget,
    NodeDownReason, PeerInfo, TrafficObserver,
};

`EnqueueError` is part of the `AsyncAdapter` contract, not of this
crate's own signatures: `enqueue` returns
`Result<(), EnqueueError<Self::Error>>`, so anyone implementing the
re-exported trait has to be able to name it. The re-export gate cannot
see that class -- it deliberately skips trait *method* signatures --
and a downstream consumer hit it by having to add `erly-erldist` as a
direct dependency to implement `AsyncAdapter` reached through here.

// Re-exports from erly-epmd-tokio. `EpmdTokioError` is what
// `DistTokioError::EpmdLookup` carries.
pub use erly_epmd_tokio::{EpmdClient, EpmdRegistration, EpmdTokioError};

// `local_node_name` and the handshake entry points hand back / take one.
pub use erly_symbols::NodeName;

// Re-exports of tokio io traits + the default stream type, so callers
// can name `DistConnection<S>` bounds without adding tokio as a direct dep.
pub use tokio::io::{AsyncRead, AsyncWrite};
pub use tokio::net::TcpStream;

/// Generic over the stream type. Default `S = TcpStream`; any
/// `S: AsyncRead + AsyncWrite + Unpin + Send` is interchangeable as the
/// transport.
pub struct DistConnection<S = TcpStream>
where S: AsyncRead + AsyncWrite + Unpin + Send
{ /* opaque */ }

/// Plaintext TCP alias: `DistConnection<TcpStream>`.
pub type TcpDistConnection = DistConnection<TcpStream>;

pub struct ConnectOptions {
    pub epmd_address: SocketAddr,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub alive_resolution: AliveResolution,
    pub dynamic_name_admission: Option<DynamicNameAdmission>,
}

pub enum AliveResolution { Decline, Replace }

/// Error returned by an async wait-pending resolver.
pub type WaitPendingError = Box<dyn Error + Send + Sync + 'static>;

pub type WaitPendingResolver = Arc<
    dyn Fn(NodeName) -> Pin<Box<dyn Future<Output = Result<(), WaitPendingError>> + Send>>
    + Send + Sync,
>;

/// Assigns a concrete node identity to an inbound dynamic-name peer.
pub type DynamicNameAssigner = Arc<dyn Fn(&str) -> Option<(NodeName, u32)> + Send + Sync>;

/// Error returned by a dynamic local-name admission callback.
pub type DynamicNameAdmissionError = Box<dyn Error + Send + Sync + 'static>;

/// Admits the exact local identity proposed by a dynamic-name acceptor.
pub type DynamicNameAdmission = Arc<
    dyn Fn(&NodeName, u32) -> Result<(), DynamicNameAdmissionError>
    + Send + Sync + 'static,
>;

pub async fn connect(
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError>;

// Test helper: bypass EPMD, connect directly to a known address.
pub async fn connect_at(
    addr: SocketAddr,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<TcpStream>, DistTokioError>;

/// Public seam for non-TCP transports: drive the initiator handshake over
/// any `S: AsyncRead + AsyncWrite + Unpin + Send`. `#[doc(hidden)]` (test /
/// advanced use).
pub async fn connect_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    peer: &NodeName,
    cookie: &str,
    options: &ConnectOptions,
) -> Result<DistConnection<S>, DistTokioError>
where S: AsyncRead + AsyncWrite + Unpin + Send;

/// Acceptor twin of `connect_with_stream`. `#[doc(hidden)]`.
pub async fn accept_with_stream<S>(
    stream: S,
    local: &HandshakeIdentity,
    cookie: &str,
    options: &AcceptOptions,
    accept_predicate: &(dyn Fn(&NodeName) -> AcceptDecision + Send + Sync),
) -> Result<DistConnection<S>, DistTokioError>
where S: AsyncRead + AsyncWrite + Unpin + Send;

impl<S: AsyncRead + AsyncWrite + Unpin + Send> AsyncAdapter for DistConnection<S> {
    type Error = DistTokioError;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error>;
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send> DistConnection<S> {
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn atom_cache_stats(&self) -> Option<AtomCacheStats>;
    pub fn local_node_name(&self) -> &NodeName;
    pub fn local_creation(&self) -> u32;
    pub fn set_traffic_observer(&mut self, observer: Arc<dyn TrafficObserver>);
    pub fn clear_traffic_observer(&mut self);
    pub fn pending_write_bytes(&self) -> usize;

    #[doc(hidden)]
    pub fn has_pending_prepared_write(&self) -> bool;

    #[doc(hidden)]
    pub fn prepare_preencoded_send(
        &self,
        send: PreparedDistSend,
    ) -> Result<PreparedDistFrame, PreparedDistSendFailure>;

    #[doc(hidden)]
    pub fn prepare_preencoded_spawn_request(
        &self,
        request: PreparedDistSpawnRequest,
    ) -> Result<PreparedDistFrame, PreparedDistSpawnRequestFailure>;

    #[doc(hidden)]
    pub fn prepared_spawn_request_term_budget(
        &self,
        request_id: &Ref,
        from: &Pid,
        group_leader: &Pid,
        module: &Atom,
        function: &Atom,
        arity: u32,
    ) -> Result<usize, PreparedDistSpawnRequestFailureKind>;

    #[doc(hidden)]
    pub fn enqueue_prepared(
        &mut self,
        frame: PreparedDistFrame,
    ) -> Result<(), PreparedFrameAdmissionFailure>;

    #[doc(hidden)]
    pub fn enqueue_prepared_with<E>(
        &mut self,
        frame: PreparedDistFrame,
        publish: impl FnOnce() -> Result<(), E>,
    ) -> Result<(), PreparedFrameCommitFailure<E>>;

    /// Encode and queue a message without flushing (accumulating-producer seam).
    pub fn enqueue(&mut self, msg: DistMessage) -> Result<(), DistTokioError>;

    /// Non-blocking partial flush; returns bytes drained from the write buffer.
    pub fn try_flush(&mut self) -> Result<usize, DistTokioError>;

    // The `AsyncAdapter` impl routes `enqueue` / `try_flush` /
    // `pending_write_bytes` to these, mapping `WriteBufferFull` to
    // `erly_erldist::EnqueueError::BufferFull` (which hands the message
    // back) and every other error to `EnqueueError::Fatal`.

    /// The net tick time / tick interval currently in force. The getters
    /// track live changes; `net_ticktime` is what OTP's
    /// `net_kernel:get_net_ticktime/0` reports (in seconds).
    pub fn net_ticktime(&self) -> Duration;
    pub fn tick_interval(&self) -> Duration;
    /// Change the net tick time on a live connection, preserving
    /// `tick_intensity`. Err(InvalidConfig) when the derived interval would
    /// fall under 1 ms. See *Live net-ticktime changes* below.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), DistTokioError>;

    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    pub fn stats(&self) -> DistConnectionStats;
    // Err(WriteBufferFull) when queued >= max_pending_writes_bytes.
    pub async fn health_check(&mut self) -> Result<(), DistTokioError>;
    // Short-timeout poll for multi-peer drivers; the inbound read is clamped
    // to `min(read_timeout, tick_interval)` so a quiet peer returns promptly.
    // Ticks/deadline still run every call, so it must be polled at least once
    // per tick interval to stay net-tick-alive.
    pub async fn poll_with_timeout(&mut self, read_timeout: Duration) -> Result<Vec<DistEvent>, DistTokioError>;
    pub async fn close(self) -> Result<(), DistTokioError>;
}

pub enum DistConnectionEvent {
    HandshakeBegin,
    HandshakeComplete { peer: NodeName, peer_creation: u32 },
    TickSent,
    TickReceived,
    BackpressureWarning { pending_bytes: usize, threshold: usize },
    BackpressureRecovered,
    PeerNotResponding,
    PeerClosed { reason: NodeDownReason },
    Closed,
}

pub struct DistConnectionStats {
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub ticks_sent: u64,
    pub ticks_received: u64,
    pub last_event_at: Option<Instant>,
    pub connected_at: Instant,
    pub current_pending_write_bytes: usize,
    pub negotiated_flags: DFlags,
    pub atom_cache: Option<AtomCacheStats>,
}

pub struct DistListener { /* opaque; EPMD-registered */ }
pub struct DistListenerNoEpmd { /* opaque; no EPMD registration */ }
pub struct AcceptedDistHandshake { /* opaque */ }

pub struct AcceptOptions {
    pub cookie_resolver: Option<AcceptCookieResolver>,
    pub epmd_address: SocketAddr,
    pub handshake_timeout: Duration,
    pub net_ticktime: Duration,
    pub tick_intensity: u32,
    pub max_pending_writes_bytes: usize,
    pub backpressure_warn_pct: u8,
    pub backpressure_recover_pct: u8,
    pub max_simultaneous_handshakes: u32,
    pub wait_pending_resolver: Option<WaitPendingResolver>,
    pub dynamic_name_assigner: Option<DynamicNameAssigner>,
}

pub enum AcceptDecision { Accept, AllowSimultaneous, Refuse, NotAllowed, UpPending }

pub enum TimeoutStage {
    Connect, Write, Read,
    HandshakeWrite, HandshakeRead,
    AcceptHandshakeWrite, AcceptHandshakeRead, CookieResolution,
    HealthCheck,
}

pub async fn bind(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListener, DistTokioError>;

pub async fn bind_without_epmd(
    local: &HandshakeIdentity,
    cookie: &str,
    listen_addr: SocketAddr,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistTokioError>;

impl DistListener {
    pub fn set_creation(&mut self, creation: u32);
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError>;
    pub async fn accept_handshake(&mut self)
        -> Result<AcceptedDistHandshake, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection<TcpStream>>, DistTokioError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn creation(&self) -> u32; // EPMD-assigned creation adopted by `bind`
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
}

impl DistListenerNoEpmd {
    pub fn local_addr(&self) -> SocketAddr;
    pub fn listen_port(&self) -> u16;
    pub fn set_accept_predicate(
        &mut self,
        predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>,
    );
    pub async fn accept(&mut self) -> Result<DistConnection<TcpStream>, DistTokioError>;
    pub async fn accept_with_timeout(&mut self, timeout: Duration)
        -> Result<Option<DistConnection<TcpStream>>, DistTokioError>;
}

impl AcceptedDistHandshake {
    pub async fn complete(self) -> Result<DistConnection<TcpStream>, DistTokioError>;
}

pub enum DistTokioError {
    EpmdLookup(erly_epmd_tokio::EpmdTokioError),
    EpmdRegister(erly_epmd_tokio::EpmdTokioError),
    PeerNotRegistered { name: String },
    Resolve { host: String, port: u16, source: io::Error },
    ResolveTimeout { host: String, port: u16 },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept(io::Error),
    SocketOption { option: &'static str, source: io::Error },
    Write(io::Error),
    Read(io::Error),
    Timeout { stage: TimeoutStage },
    CookieResolution { source: CookieResolverError },
    ClosedDuringHandshake { reason: CloseReason },
    AuthFailed { stage: AuthStage },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: DFlags },
    EncodeOnSend(DistError),
    DecodeAfterHandshake(DistError),
    WriteBufferFull { pending_bytes: usize },  // queued >= max_pending_writes_bytes
    PeerNotResponding,
    InvalidConfig { reason: &'static str },
    TooManyPendingHandshakes { limit: u32 },
    Closed,
    AcceptRefused { peer: Option<NodeName>, decision: AcceptDecision },
    WaitPendingRejected { source: WaitPendingError },
    PeerStatusNok,
    PeerStatusNotAllowed,
    HandshakeFrameTooLarge { len: usize, max: usize },
    ConnectionAliveDeclined,
    DynamicNameRejected {
        name: NodeName,
        creation: u32,
        source: DynamicNameAdmissionError,
    },
    PeerAbortedAlive,
    BadAliveReply { got: Vec<u8> },
}
```

`TimeoutStage` retains the blocking adapter's transport stages and adds
`CookieResolution` for awaiting a name-qualified cookie owner. The enums
remain local because the async crate has no runtime dependency on its blocking
sibling.

### What's in v0.1

Inbound options can supply an async cookie resolver. The original sans-io
handshake pauses before its challenge and emits the final validated or assigned
peer name, including simultaneous and accepted `alive` paths. The adapter awaits
that resolver once under the handshake timeout and resumes the same machine. `None` keeps
the bind-time cookie; an explicit empty result retains ordinary authentication.
A typed `CookieResolverError` rejects that handshake before challenge
publication and never selects the bind-time cookie as a substitute.
Dropping the adapter future drops the pending handshake and cannot resume it
later; cancellation of work admitted by the resolver follows that owner's
contract. All TCP listener and generic stream paths use this same boundary. Debug
output reports only whether a resolver is configured.

- Async TCP connect with optional timeout.
- EPMD lookup via `erly-epmd-tokio` (Wave 2 sibling).
- Full dist handshake including DFLAG negotiation, atom cache
  setup, optional spawn / alias features.
- `AsyncAdapter` impl with `Vec<DistEvent>` return on `poll`
  (preserves the codec's `Closed`-exactly-once contract;
  see ADR 0028).
- `DistListener` for accepting inbound dist connections
  (consumed by `erly-node-tokio`), including split
  socket-accept / handshake completion for spawned handshake tasks.
- `bind` adopts the EPMD-assigned creation: after the `ALIVE2_REQ`
  registration succeeds it overwrites the caller's placeholder
  `HandshakeIdentity::creation` with the value EPMD returned, so every
  accepted connection advertises the current incarnation's creation
  (`DistConnection::local_creation` reflects it) and `DistListener::creation()`
  exposes it for a caller minting local pids/ports/refs. Mirrors OTP's
  `net_kernel:set_node(Node, Creation)` -> `erlang:setnode(Node, Creation)`
  (`lib/kernel/src/net_kernel.erl`), where the `erl_epmd:register_node/3`
  creation becomes the node's own.
- Registered and externally managed listeners expose `set_creation` so a
  node coordinator can finalize the local incarnation after registration and
  before any accept clones the handshake identity.
- Acceptor policy parity with the blocking sibling for normal accept,
  `ok_simultaneous`, `not_allowed`, `nok`, and `up_pending`.
- Inbound dynamic-name assignment through `dynamic_name_assigner`;
  assigned names still pass through the accept predicate, and
  unset or rejected assignments return `not_allowed`.
- Outbound dynamic-name admission through the synchronous,
  nonblocking `dynamic_name_admission` callback. It runs after
  `named:` validation and before a challenge reply. `None`
  auto-accepts for compatibility; callback errors retain their
  typed source in `DistTokioError::DynamicNameRejected`.
- `health_check` for liveness probing. It ticks on demand
  regardless of what is already queued and has no OTP analogue
  (OTP ticks only from `dist_util:need_to_tick/4`, which requires
  an empty send queue), so it carries the same pre-append
  watermark as `enqueue` and returns `WriteBufferFull` rather than
  growing the buffer four bytes per call against a peer that
  stopped reading. The periodic tick inside `poll` deliberately
  does *not*: `dist_util.erl:1235-1236` ticks a hidden peer that
  has pending writes, and refusing there would turn backpressure
  into a poll error that discards inbound events.
- `stats` for per-connection counters (bytes in/out, ticks,
  rpcs, backpressure waterline).
- `set_net_ticktime` for changing the keepalive cadence on a live
  connection, with `net_ticktime` / `tick_interval` getters. See
  *Live net-ticktime changes* below.
- Prepared-frame admission for a runtime that encoded ETF under its own
  bounded scheduler lease. Admission succeeds only when older output has
  drained and the complete frame fits `max_pending_writes_bytes`. The frame is
  retained as the FIFO write head. `try_flush` advances one retained segment,
  capped to 64 KiB, and later ordinary output cannot overtake it. Refusal
  returns the exact frame.

### The read window is a window for *events*, not for one read

`poll` and `poll_with_timeout` read until the codec decodes
something or the read window expires -- not once per call. The
distinction is load-bearing, because a read that decodes nothing
is common on a healthy connection: any read that lands mid-frame
produces no events, and so does every read that completes a
`DFLAG_FRAGMENTS` fragment, since reassembly buffers it silently
until the last one arrives. A 10 MiB message is ~160 fragments at
`FRAGMENT_SIZE` and ~2500 reads at the 4 KiB read scratch, and
before the loop landed every one of those calls returned the same
empty vector a genuinely quiet peer returns.

That made "no events" ambiguous, and the ambiguity is what cost
the throughput: every multi-peer driver parks between poll rounds,
so a receiving node slept out its idle interval with the next
chunk already sitting in the socket buffer. Measured against a
real OTP sender with a 50 ms window and a 50 ms park: 2644 polls
and 135.3 s for 10 MiB (75 KB/s) before, 2 polls and 117 ms after.
The blocking sibling has always looped here, so this is the
sibling equivalence ADR 0016 asks for rather than a new policy.

An idle connection pays nothing for it. The loop re-enters only
after a read that returned bytes, so a quiet peer still spends the
whole window inside one `timeout` and returns once -- measured
identical under `strace -c` (49 polls, 270 vs 269 `epoll_wait`, 8
vs 8 `read` over a 5 s idle drive loop). Anything that *does*
decode -- a tick, a complete frame, a `Closed` -- still returns on
the pass that decoded it, so the tick send and the dead-peer
deadline, both serviced once per call before the read, keep their
cadence.

The read scratch stays at 4 KiB. Raising it to `FRAGMENT_SIZE`
(64 KiB) cuts the syscall count 16x but moved the 10 MiB drain
only from 14.0 ms to 12.0 ms, which does not buy 16x the
per-connection footprint on a large mesh.

### Live net-ticktime changes

`set_tick_configuration(time, intensity)` applies an owning coordinator's
initial kernel configuration after transport construction, before or between
polls. It validates both inputs before changing either, preserves the
consumed fraction of the outstanding dead-peer deadline, and supplies the
divisor retained by later `set_net_ticktime` calls. It does not alter socket,
handshake, write-buffer, or connection ownership. Divisors outside 4..=1000
and intervals below one millisecond are refused without state changes.

`next_tick_deadline` projects the original last-write time plus the current
tick interval through the same live-connection and visible/hidden traffic
predicate as the periodic tick decision. An outer idle wait can use that
absolute deadline without adding another interval after a bounded read.
Ineligible visible backpressured output has no periodic deadline, so this
query does not turn its already-due tick into a busy loop. Ordinary socket
wakes and connection polling remain owned by the caller.


`ConnectOptions::net_ticktime` / `AcceptOptions::net_ticktime` are
the *initial* value, not a frozen one.
`DistConnection::set_net_ticktime` changes it on an established
connection; the next `poll` / `poll_with_timeout` reads the new
value for its tick decision and its read window.
`tick_intensity` is preserved, exactly as OTP's
`net_kernel:set_net_ticktime/2` does ("We need to preserve tick
intensity and net tick time needs to be a multiple of tick
intensity...").

The change is refused with `InvalidConfig` when the derived
interval would fall under 1 ms -- the same predicate
`ConnectOptions` validation applies at connect time, and OTP's own
floor seen from the other side (`net_kernel` clamps a requested
ticktime below the intensity to `{I, 1}`: "Max 1 tick per
millisecond implies that minimum net tick time equals intensity").
Erly refuses instead of clamping so a caller implementing
`set_net_ticktime/2` learns its request was not honoured.

**The not-responding deadline is rescaled, not recomputed.** OTP's
dead-peer detection is count-based: `dist_util:send_tick/2` keeps a
`#tick{tick, ticked}` pair and returns `{error, not_responding}`
only after `tick_intensity` consecutive tick events with no advance
in the OS-level read counter. A ticktime change never touches that
count -- `net_kernel` messages only the *ticker* process and never
notifies the connection owner -- so a peer that has missed `k` of
`intensity` ticks still gets `intensity - k` more tick periods, at
the new period, before it dies. `AsyncDistState`'s deadline is the
continuous analogue of that count, so the faithful translation of
"the count survives the change" is "the fraction of the deadline
already consumed survives the change": the remaining time scales by
`new / old`. Recomputing the deadline as `last_read_at +
net_ticktime` would declare a healthy connection dead the instant a
caller shortened the ticktime past its current silence -- something
OTP cannot do.

That is why `AsyncDistState` carries `not_responding_at` alongside
`last_read_at`. The latter is an observation (when bytes last
arrived); the former is the decision deadline, a function of both
that observation and the ticktime history. They coincide except
after a live ticktime change.

What is *not* here is OTP's transition protocol. Rounding the
requested ticktime up to a multiple of the intensity, running an
aux ticker at the faster of the two intervals for the transition
period so the peer never sees a gap longer than the old one,
deferring a *shortening* to the end of that period, and answering
`{ongoing_change_to, T}` meanwhile are all fleet-level concerns and
belong to the caller driving many connections. This crate supplies
the two primitives that protocol needs: the setter, and
`health_check` as the on-demand tick.

Because the setter takes `&mut self` it can only run between
polls, so no poll in flight observes a half-applied change; a poll
already parked in its read window does not return early, so a
shortened cadence begins from the next call.

### What's in v0.1 (additions, unreleased): pluggable transport (dreamvm ADR 0035)

(The "ADR 0035" here is the *dreamvm* workspace's
`0035-pluggable-distribution-transport.md`, not this repo's ADR
0035, which covers the inbound spawn-request seam.)

`DistConnection` becomes generic over `S: AsyncRead + AsyncWrite +
Unpin + Send` with a default of `TcpStream`. Plain TCP remains the
default instantiation (`DistConnection<TcpStream>` alias
`TcpDistConnection`); any stream implementing the bounds is now
interchangeable as the transport. The I/O driver is written once
in this crate (transport.rs's `flush_write_buf` and
`try_flush_write_buf`), parameterised over `S`.

- `pub struct DistConnection<S = TcpStream>` with the bounds on `S`.
  Default type parameter keeps every downstream consumer
  (`erly-cluster-tokio`, `erly-rpc-tokio`, `erly-dist-pool-tokio`,
  `erly-node-tokio`, the `erly-X-tokio` clients) source-compatible:
  no turbofish required at existing call sites that referenced
  `erly_erldist_tokio::DistConnection` as a default-tp agent
  parameter.
- `pub type TcpDistConnection = DistConnection<TcpStream>;` for
  callers that prefer an explicit name.
- Two `#[doc(hidden)] pub` seams for non-TCP transports:
  `connect_with_stream<S>(stream, local, peer, cookie, options)` and
  `accept_with_stream<S>(stream, local, cookie, options, predicate)`.
  They drive the full dist handshake over any `S` and return a
  `DistConnection<S>`. `connect` / `connect_at` and the listener
  accept path remain TCP-specific (`S = TcpStream`).
- TCP-specific setup (`set_nodelay`) moved from the generic
  handshake driver into the TCP-specific call sites (the listener
  accept path and the `connect` / `connect_at` TCP setup), since
  `set_nodelay` is `TcpStream`-specific and does not belong in a
  generic-over-`S` driver.
- `try_flush_write_buf` switched from `TcpStream::try_write`
  (TCP-specific) to `Pin::poll_write` with a noop waker (generic
  over `S: AsyncWrite + Unpin`), treating `Pending` as `WouldBlock`.
  Same non-blocking semantics, same backpressure properties; works
  for any `AsyncWrite` stream. The TLS sibling already used this
  pattern for its non-blocking flush.
- New test `tests/in_memory_transport.rs`: drives a
  `DistConnection<tokio::io::DuplexStream>` pair end-to-end through
  an in-process byte pipe (no TCP, no EPMD, no listener). Both sides
  complete the dist handshake over the pipe via the new seams and
  exchange a real `RegSend` message in both directions. A second
  case verifies the `Closed`-exactly-once contract on peer drop.
  This is the proof that dreamvm's in-memory transport use case
  (dreamvm ADR 0035 Option B's load-bearing claim) is realisable
  on top of the generic driver.

  The default type parameter makes the change source-compatible at
  the call site: existing `use erly_erldist_tokio::DistConnection`
  references continue to resolve to `DistConnection<TcpStream>`. The
  crate version stays at 0.1.0 (unreleased); the generic surface
  ships as part of the first v0.1 cut.

### Out of scope

#### Out-of-domain
- **TLS.** Handled by sibling `erly-erldist-tls-tokio`.
- **Blocking I/O.** Handled by `erly-erldist-blocking`.
- **`LocalAsyncAdapter` (non-`Send`) impl.** This crate
  implements only `AsyncAdapter` (Send-bounded). A
  `erly-erldist-tokio-local` sibling would slot in for
  thread-per-core / `LocalSet` callers whose *stream* or
  surrounding state is non-`Send`. It is not needed to run this
  crate on a current-thread runtime -- `DistConnection<S>` bounds
  the stream, not the future, and drives unchanged under
  `Builder::new_current_thread()`. See the Measured-and-declined
  entry below for why the performance case for it did not hold.

#### Measured and declined

Neither out-of-domain nor engineering-deferred: in-domain work
that a measurement decided against. A future release does not
pick it up unless the evidence changes.

- **io_uring socket backend.** Measured and declined; see ADR
  0037, as amended by ADR 0038. The proposal was a Linux-only,
  default-off Cargo feature collapsing the per-round-trip
  read+write syscall pair via `io_uring` submission queues, gated
  by the >=20% improvement criterion in dreamvm's ADR 0009. Two
  things foreclose it, and the load-bearing one is not a number.
  `benches/dist_rtt.rs` decomposes the small-message round trip:
  ~1.6 us is codec and state machine, ~1.8 us is the kernel
  moving the bytes. The widest defensible reading of what a
  backend could reach -- the whole
  `transport_floor/blocking_tcp` to `transport_floor/tokio_tcp`
  gap, ~1.1 us -- is 19-21% of a production-shape round trip,
  which straddles the bar rather than clearing it, and ADR 0037's
  "under 10%" does not survive the corrected baseline. But that
  gap is futures and waker machinery that an `io_uring`
  completion still pays; what the ring actually removes is
  syscall entry and exit, a few hundred nanoseconds against a
  1.8 us kernel floor that is mostly copy and TCP state -- under
  5%. `IORING_SETUP_SQPOLL` would do better by busy-polling the
  ring inline, and is independently foreclosed by the pool-tier
  idle-CPU budget in `docs/stewardship/performance-bar.md`. The
  argument that does not depend on a measurement at all: both
  implementation routes break the `AsyncRead + AsyncWrite`
  transport seam this crate's pluggable-stream shape rests on.
  `tokio-uring`'s stream is ownership-passing (`BufResult`) by
  necessity and needs its own runtime, and the low-level
  `io-uring` bindings put the unsafe here, in a workspace that is
  `#![forbid(unsafe_code)]`, where a mid-read drop of `poll` --
  which the trait documents as legal -- would leave the kernel
  writing into freed memory. Reopening needs a workload whose
  codec and scheduler shares are small and whose syscall share is
  large; bulk large-frame transfer is the plausible candidate,
  and it is not this workload.
- **`erly-erldist-tokio-local` as a latency optimisation.**
  Measured and declined; see ADR 0038. ADR 0037 promoted the
  deferred current-thread sibling from an ergonomic item to one
  with a measured ~58% payoff. That number was the cost of
  `Runtime::block_on` placement, not of the multi-thread
  scheduler. Once the driver is a spawned task, the current-thread
  runtime is worth ~10% on loopback, ~18% over a veth pair, and
  under 1% once netem adds 50 us of wire latency. A caller who
  wants a current-thread runtime also does not need a new crate
  to have one: every current-thread measurement in ADR 0038
  drives the shipped `DistConnection<TcpStream>` unchanged. The
  crate remains justified only by a caller with a non-`Send`
  stream or non-`Send` surrounding state, which is the
  out-of-domain entry above, not a performance claim.
- **Bounded spin before parking.** Declined; see ADR 0038.
  `docs/stewardship/performance-bar.md` permits bounded
  spin-then-park where it earns its place, so the lever was open.
  It has nothing to recover here: in the production shape
  (`mt_two_tasks` on loopback) there are 0.000 parks per round
  trip to elide. Spinning would trade idle CPU for a term that is
  already absent, whatever a park costs. ADR 0038 originally
  offered a netem-measured park price as a second leg and has
  withdrawn it; the park count is the argument.

## Definition of done for v0.1

- [x] `cargo build --workspace` clean.
- [x] `cargo clippy --workspace --all-targets -- -D warnings`
  clean.
- [x] `cargo test --workspace` passes.
- [x] `cargo xtask check-layers` passes; this crate at layer 5.
- [x] `just preflight` passes.
- [x] Differential oracle inherited from `erly-erldist` per
  ADR 0016; `sibling_equivalence_oracle` in `tests/realotp.rs`
  connects both the blocking and tokio adapters to the same
  OTP peer and asserts identical peer name and mandatory
  flag bits post-handshake.
- [x] OtpFixture integration tests: `connect_poll_close`,
  `sibling_equivalence_oracle`, `bind_adopts_epmd_assigned_creation`
  (plus loopback-only variants for listener, simultaneous,
  up_pending, dynamic-name, predicate, and handshake-limit
  paths -- all in `tests/realotp.rs`).
- [x] Cancellation-safety documented at each async entry point
  (see doc comments on `AsyncAdapter::poll` and
  `poll_with_timeout`; `poll_with_timeout` tests verify the
  bounded read-window contract at `tests/unit.rs`).
- [x] Health-check test: `health_check_does_not_lose_application_messages`
  and `health_check_failed_tick_send_records_send_net_tick_failed`
  in `tests/unit.rs`.
- [x] Listener accept test: `listener_accept_no_epmd` and
  `bind_adopts_epmd_assigned_creation` in `tests/realotp.rs`;
  acceptor error propagation tests
  `acceptor_rejects_dynamic_name_without_assigner` and
  `acceptor_eof_after_send_name_returns_closed_during_handshake`
  in `tests/unit.rs`.

## Trust model

Same as `erly-erldist-blocking`: trust the bytes from the
configured cookie-authenticated peer. Decode errors surface as
typed errors. No defence against a hostile peer beyond what
the dist handshake provides.

## Test strategy

- Differential against `erly-erldist-blocking` on every
  encode/decode operation (sibling-equivalence).
- OtpFixture integration tests with the `mise.toml`-pinned
  toolchain.
- Cancellation-safety tests at each `.await` point.
- Tick-cadence and dead-peer-deadline behaviour is asserted
  against the decision functions (`should_send_tick`,
  `is_peer_not_responding`) rather than observed timing, so the
  live net-ticktime tests carry no wall-clock race. The blocking
  sibling asserts the same behaviour end-to-end through its poll
  loop with an injected clock.

Note: framing round-trip property tests live at the `erly-erldist`
sans-io layer (which already carries them). This crate wraps the
sans-io codec without adding framing logic of its own, so there is
nothing to cover here that isn't already covered there.

## Performance budget

- Workload: small-message round trip on an established
  connection -- `send` a `DistMessage::Send` carrying one atom
  (35 bytes on the wire steady-state), `poll` the reply. This is
  dreamvm's latency-sensitive path and the workload the ADR 0015
  deferral was waiting for. Connection setup is a separate,
  cold-path concern: connect latency is dominated by the TCP
  round-trips and the handshake, not by this adapter.
- Budget: under 8 us per small-message round trip over loopback
  on a multi-thread tokio runtime **with the driver on a spawned
  task**, under 7 us on a current-thread runtime, and under
  2.5 us with the socket removed (the codec and state-machine
  floor). The multi-thread figure is stated against the spawned
  shape deliberately: driving the same connection from
  `Runtime::block_on` costs roughly 2.4x that and is a caller
  mistake, not a budget this crate accepts. Partial writes
  advance through the reusable write buffer without shifting the
  queued suffix. Idle: zero CPU (parked at the read future).
- Benchmarks: `crates/erly-erldist-tokio/benches/dist_rtt.rs`
  (Criterion, `cargo bench -p erly-erldist-tokio`). It does not
  just time the round trip -- it decomposes it against a codec
  floor (`tokio::io::duplex`, no socket), a kernel floor
  (blocking `std::net`), and the same async bytes under four
  driver placements.
- Measured on an idle 24-core x86_64 Linux 7.1 host, one
  Criterion run: `dist_rtt/duplex` 1.62 us,
  `transport_floor/blocking_tcp` 1.82 us,
  `transport_floor/tokio_tcp` 2.92 us,
  `transport_floor/tokio_tcp_tasked` 8.44 us,
  `dist_rtt/tcp_current_thread` 4.65 us,
  `dist_rtt/tcp_current_thread_two_tasks` 4.85 us,
  `dist_rtt/tcp_spawned` 5.23 us, `dist_rtt/tcp_two_tasks`
  5.76 us, and `dist_rtt/tcp` (the `block_on` shape) 11.85 us.
  Absolute point estimates move 12-49% run to run on this host,
  so read the paired comparisons, not the absolute deltas: this
  run puts `tcp` -> `tcp_spawned` at 55.8% and `tcp_two_tasks` ->
  `tcp_current_thread_two_tasks` at 15.7%, against 58.8% and
  10.4% for ADR 0038's six independent repetitions.
- What that decomposition says. **Driver placement is the largest
  term.** `tcp` and `tcp_spawned` run the identical future on the
  identical runtime and differ by 58.8%, because `Runtime::block_on`
  polls the future on the calling thread -- not a worker, never
  the owner of the I/O driver -- so every readiness event is a
  cross-thread handoff: 1.93 voluntary context switches per round
  trip against 0.000 for the spawned shape. Runtime *flavour* is
  a second-order term once placement is right: 10.4% on loopback,
  18.1% over a veth pair, and 0.2-0.7% once netem adds wire
  latency. Neither term is reachable by a socket backend.
  ADR 0038 carries the evidence, including the loaded-runtime and
  non-loopback cases; ADR 0037 carries the io_uring decline that
  rests on it.

## Runtime stance

Tokio multi-thread runtime. `AsyncAdapter` futures are
`Send`-bounded. Note that this bounds the *futures*, not the
runtime: `DistConnection<S>` requires only `S: AsyncRead +
AsyncWrite + Unpin + Send`, and drives unchanged on a
`Builder::new_current_thread()` runtime. A caller needs the
`LocalAsyncAdapter` sibling (`erly-erldist-tokio-local`, not
built) only for a non-`Send` stream or non-`Send` surrounding
state, not to use a single-threaded runtime.

### Drive the connection from a spawned task

The single most expensive thing a caller can do to this crate's
latency is drive a connection from `Runtime::block_on` on a
multi-thread runtime:

```rust
// ~2.4x the round-trip latency, for no reason.
runtime.block_on(async { conn.poll().await })

// What to do instead.
runtime.block_on(async {
    tokio::spawn(async move { conn.poll().await }).await
})
```

`block_on` polls the future on the **calling** thread. That
thread is not a worker and never owns the tokio I/O driver, so
every socket readiness event has to cross threads: a worker
blocks in `epoll_wait`, wakes, and futex-wakes the blocked
`block_on` thread. Measured at 1.93 voluntary context switches
per round trip, against 0.000 for the identical future reached
through `tokio::spawn` on the identical runtime -- and 58.8%
slower for it. The effect does not depend on `worker_threads`
(53-59% at 1, 2, 4 and 24), because the `block_on` thread is not
a worker at any of them.

This is easy to do by accident. It is the natural shape for a
benchmark harness, for a synchronous `main` that owns a runtime,
and for a test; ADR 0037's own benchmark measured it and drew a
conclusion about the multi-thread scheduler from it.

Runtime flavour is a much smaller, second-order choice once the
driver is spawned: a current-thread runtime is ~10% faster on
loopback, ~18% over a veth pair, and within noise once there is
real wire latency. It is worth reaching for in one specific case
-- a runtime whose workers are saturated with CPU-bound work,
where a dedicated current-thread runtime on its own OS thread
keeps the dist driver out of the queue (~40% at an equal
OS-thread budget). That is latency isolation, not scheduler
overhead. See ADR 0038.

MSRV per the workspace pin (1.75+ per ADR 0028).

## Dependencies

Runtime:
- `erly-erldist` (sans-io codec + trait definitions)
- `erly-epmd-tokio` (EPMD lookup)
- `erly-symbols` (NodeName, identity types)
- `tokio` (`net`, `io-util`, `time`, `rt`, `sync`, `macros` features)
- `bytes` (buffer management)
- `thiserror`

Dev-only:
- `erly-etf` (Term encoding; used in unit test message construction)
- `erly-otp-harness`, `erly-erldist-blocking`, `erly-rpc` (integration test helpers)
- `tokio` (`rt-multi-thread`, `test-util` features)

## Open questions

1. **`erly-erldist-tokio-local` for `LocalAsyncAdapter`**:
   serves Pattern G / per-core callers. Same crate shape
   with `Rc` instead of `Arc`. The trait exists in
   `erly-erldist`; a concrete `Rc`-based impl is speculative
   ergonomics whose shape depends on the thread-per-core
   caller's ownership model. ADR 0038 settled the part that
   was not speculative: there is no latency case for it (see
   Measured and declined), so the open question is purely
   whether a caller turns up whose stream or surrounding state
   is genuinely non-`Send`. Nothing about running on a
   current-thread runtime requires it.

## Notes on shape

Direct sibling of `erly-erldist-blocking`. Public API
mirrors as closely as the sync/async distinction allows.
Callers switching between blocking and async typically
need only `use` path changes plus `.await` insertion.
