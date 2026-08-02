# erly-erldist-blocking

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `erly-symbols`,
`erly-erldist`, `erly-epmd-blocking`)

## What this crate is

The synchronous TCP I/O adapter for `erly-erldist`. Drives
the sans-io `Handshake` and `Connection` state machines over
`std::net::TcpStream`, owning the socket lifetime, the 4-byte
length-prefix framing buffer, the keepalive (tick) timer, and
write coalescing. No runtime, no async, no third-party socket
abstractions.

This is the larger of the two blocking adapters. Together with
`erly-epmd-blocking` (phase 4 item 17) it forms the sync I/O
surface for cluster introspection tools. A node that wants to
RPC into a real BEAM cluster wires
`erly-epmd-blocking::port_please` into `erly-erldist-blocking::
connect`, then drives `erly-rpc` over the resulting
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
one layer down in `erly-erldist`; the adapter's job is only
to drive bytes through it.

## Implementation notes

The `check_ip` subnet filter mirrors OTP's `check_ip/2` in
`inet_tcp_dist.erl:559-589`. Both the plaintext and TLS adapters share
the gate via this crate's `check_ip` module (`is_same_subnet`,
`check_ip_for_peer`); `erly-erldist-tls-blocking` reuses it through its
dependency on this crate. The filter scans every interface from
`if_addrs::get_if_addrs()` and applies the bitwise
`PeerIp band Netmask =:= IfaceIp band Netmask` test against each
interface in turn, permitting on the first match and rejecting only when
no interface matches -- the same algorithm OTP runs via `inet:getif/1`
plus the recursion at `inet_tcp_dist.erl:583-589`. The one deliberate
divergence is the `get_if_addrs()`-error path: erly permits rather than
rejecting (a filter that cannot enumerate interfaces is itself
best-effort; rejecting every connection in that state is harsher than
the gate's contract warrants).

Acceptor-side integration test against a real OTP node
(`tests/realotp.rs` acceptor half) is deferred (see Out of
scope, Deferred); when written it will self-skip via inline
toolchain checks (no `#[ignore]`-gating). Unit-level acceptor
tests cover the wire sequence against the in-process harness.

## Scope

A `DistConnection` value that owns the post-handshake `TcpStream`
plus the `Connection` state machine, a `connect` initiator
function that performs the EPMD lookup, TCP connect, and
handshake exchange in one call, a `DistListener` value plus a
`bind` constructor that mirrors `connect` for the acceptor
direction, a lifecycle event stream exposing handshake / tick /
backpressure / close transitions, proactive backpressure
surfaces with configurable thresholds, a pluggable `ClockSource`
for tick-timer testing, a `health_check` round-trip probe, and a
`DistConnectionStats` counters accessor. A small `TickConfig`
holds keepalive plus backpressure-threshold parameters.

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
    pub fn send_blocking(&mut self, msg: DistMessage, deadline: Instant) -> Result<(), DistBlockingError>;
    pub fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError>;
    pub fn peer(&self) -> &PeerInfo;
    pub fn negotiated_flags(&self) -> DFlags;
    pub fn close(self) -> Result<(), DistBlockingError>;
    pub fn into_inner(self) -> (TcpStream, Connection);

    /// Drains lifecycle events accumulated since the previous call.
    /// Independent of `poll`'s protocol-event stream.
    pub fn lifecycle_events(&mut self) -> Vec<DistConnectionEvent>;
    /// Current pending-write buffer occupancy. Pairs with the
    /// backpressure lifecycle events for proactive flow control.
    pub fn pending_write_bytes(&self) -> usize;
    /// The net tick time / tick interval currently in force. The
    /// getters track live changes; `net_ticktime` is what OTP's
    /// `net_kernel:get_net_ticktime/0` reports (in seconds).
    pub fn net_ticktime(&self) -> Duration;
    pub fn tick_interval(&self) -> Duration;
    /// Change the net tick time on a live connection, preserving
    /// `tick_intensity`. Err(InvalidTickConfig) when the derived
    /// interval would fall under 1 ms. See *Live net-ticktime
    /// changes* below.
    pub fn set_net_ticktime(&mut self, net_ticktime: Duration) -> Result<(), DistBlockingError>;
    /// Round-trip probe. Encodes an `erlang:node()` RPC via the
    /// canonical rex path and waits for the reply. Returns the
    /// observed RTT on success.
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, DistBlockingError>;
    /// Snapshot of cumulative connection counters.
    pub fn stats(&self) -> DistConnectionStats;
}

impl Drop for DistConnection { /* graceful shutdown */ }

// Canonical impl of the sans-io `Adapter` trait (defined in
// `erly-erldist`) over `std::net::TcpStream`. Callers naming
// the trait pull it from `erly-erldist` (or via this crate's
// re-export); the impl ships here next to the type.
impl erly_erldist::Adapter for DistConnection {
    type Error = DistBlockingError;
    fn send(&mut self, msg: DistMessage) -> Result<(), DistBlockingError>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, DistBlockingError>;
}
```

`Adapter`, `AtomCacheStats`, `AuthStage`, `CloseReason`,
`Connection`, `DFlag`, `DFlags`, `DistError`, `DistEvent`,
`DistMessage`, `HandshakeIdentity`, `HandshakeRole`,
`MonitorTarget`, and `PeerInfo` are re-exported from
`erly-erldist`. Callers that hold `DistBlockingError`
variants referencing these types (e.g. `AuthStage`,
`CloseReason`, `DFlag`, `DistError`) do not need a direct
`erly-erldist` dependency. The adapter adds no new wire
types; it converts bytes <-> typed values purely by
delegating to the state machine.

### Shared blocking driver: `BlockingTransport`, `BlockingDistState`, `DriverError`

The post-handshake I/O loop is factored out of `DistConnection`
into a transport-agnostic driver that both this crate and
`erly-erldist-tls-blocking` share. The public surface:

- `pub trait BlockingTransport: Read + Write` -- the abstraction
  the driver loops over. Methods: `set_nonblocking`,
  `shutdown_write`, `socket_fd`. Impled
  for `std::net::TcpStream` in this crate; `erly-erldist-tls-
  blocking` impls it for its `TlsStream` enum. Monomorphised at
  compile time -- no vtable on the hot path.

  "Blocking" names the caller-facing API, not the socket mode.
  The socket is in **non-blocking mode for the connection's whole
  post-handshake life**: the driver parks in `select(2)` for
  readiness and then issues reads and writes that never sleep in
  the kernel. The construction sites
  (`handshake::build_dist_connection` here,
  `TlsDistConnection::build` in the TLS sibling) flip the mode
  once, after the handshake, and surface a failure as
  `SocketOption { option: "nonblocking", .. }`.
- `pub struct BlockingDistState` -- the shared bookkeeping
  (read / write buffers, lifecycle queue, tick state, stats,
  atom-cache snapshot, peer info). Wrapper types
  (`DistConnection`, `TlsDistConnection`) hold one of these
  alongside their transport-specific field, and delegate every
  `send` / `poll` / `health_check` / `send_blocking` / `close`
  call into the driver functions. Field access is gated behind
  `pub fn` accessors (`peer_info`, `negotiated_flags`,
  `write_buf_len`, `drain_lifecycle_events`, `stats`,
  `net_ticktime`, `tick_interval`, `set_net_ticktime`); cross-
  crate field reads are not permitted. `set_net_ticktime` lives
  here rather than only on `DistConnection` so the TLS sibling
  gets the same live-ticktime primitive without duplicating the
  deadline arithmetic.
- `pub enum DriverError` -- the error type the driver functions
  return. Implements `Display` + `std::error::Error`. Per-
  adapter error types (`DistBlockingError`,
  `TlsDistBlockingError`) provide `From<DriverError>` mappings.
- `pub fn driver::{poll, send, send_blocking, health_check, close}`
  -- the driver entry points, all generic over
  `T: BlockingTransport`.
- `pub fn is_timeout_error(e: &io::Error) -> bool` -- the
  canonical `TimedOut | WouldBlock` classifier, exposed so sibling
  adapter crates do not duplicate the predicate. Valid only on the
  **handshake** path, where the socket is blocking under an
  explicit `SO_RCVTIMEO` / `SO_SNDTIMEO`. The steady-state driver
  does not use it: on a non-blocking socket `WouldBlock` means
  "retry" and `TimedOut` means a real `ETIMEDOUT` on a connection
  the kernel has given up on, and folding those together hides a
  dead peer until the net-tick deadline fires.
- `pub fn wait_readable_until(fd: BorrowedFd<'_>, deadline: Instant)
  -> io::Result<bool>` and `pub fn wait_writable_until(..)` --
  bounded `poll(2)` waits returning `Ok(true)` on readiness and
  `Ok(false)` on the deadline. How a non-blocking socket waits;
  `pub` so the TLS sibling bounds its `close_notify` drain with the
  same wait rather than a temporary `SO_RCVTIMEO`.
- `pub fn accept_before_deadline(listener: &TcpListener, deadline:
  Instant) -> io::Result<(TcpStream, SocketAddr)>` -- accept one
  connection, parking the thread in `poll(2)` until the accept
  queue is non-empty or `deadline` passes. Reports
  `io::ErrorKind::TimedOut` on the deadline; every other error is
  the accept's own, so the caller classifies it. Exposed for the
  same reason as `is_timeout_error`: the TLS sibling's
  `accept_with_timeout` shares this implementation rather than
  copying the wait.

A future sibling adapter (e.g. a `erly-erldist-tls-tokio` async
variant) would impl `BlockingTransport` for its own transport
type and reuse the driver and state. ADR 0009 same-layer DAG
applies: both adapter crates live at layer 5, with TLS depending
on plaintext for the shared surface.

#### Lifecycle: graceful close vs `Drop`

`DistConnection::close(self)` consumes the value, calls the
driver's close path (flush + write-side shutdown), and returns
any error to the caller. `Drop` runs the same close path
best-effort and swallows errors; callers wanting to observe
close failures must call `close()` explicitly and use `?` or
inspect the returned `Result`. Discarding `close()` via
`let _ = conn.close();` is equivalent to letting `Drop` run.

`DistConnection::poll` honours the `Adapter` trait's closure
contract: at the first detection of peer EOF, missed-tick
timeout, socket I/O error, or post-handshake decode failure,
it emits `DistEvent::Closed` once before returning the
canonical `Err(...)` on subsequent calls. See the
`Adapter` doc-comment in `erly-erldist` for the full
contract.

### `connect` -- initiator flow

A single call performs the full setup:

1. **EPMD port lookup.** Calls
   `erly_epmd_blocking::port_please(peer.name(), peer.host(),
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
   - `HandshakeEvent::MissingMandatoryFlag { flag }` (one per
     absent flag) accumulate into a single
     `DistBlockingError::MissingMandatoryFlags { missing }`.
   - `HandshakeEvent::Closed { reason }` ->
     `DistBlockingError::ClosedDuringHandshake { reason }`.
   - A validated dynamic local-name proposal is auto-accepted before
     processing the challenge. This preserves the blocking API's existing
     behavior while the core state machine now pauses for an explicit
     decision.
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

### Acceptor: `DistListener`

`DistListener` owns a `TcpListener` plus the acceptor
configuration. `DistListener::bind` registers the listening
port with EPMD via `erly-epmd-blocking::register_node`.
`DistListener::accept` blocks waiting for an inbound connection,
drives the acceptor handshake to completion, and returns a
fully-established `DistConnection` ready for `send` / `poll` --
indistinguishable from one produced by `connect`.

```text
pub fn bind(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListener, DistBlockingError>;

pub struct DistListener { /* opaque */ }

impl DistListener {
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError>;
    pub fn accept_with_timeout(&mut self, timeout: Duration) -> Result<DistConnection, DistBlockingError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    /// Optional caller hook to accept / reject by peer
    /// `NodeName` before the cookie challenge.
    pub fn set_accept_predicate(&mut self, predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>);
}

pub struct AcceptOptions {
    pub epmd: erly_epmd_blocking::ConnectOptions,
    pub handshake_timeout: Duration,
    pub tick: TickConfig,
    pub max_simultaneous_handshakes: u32,           // bounded; default 16
    pub wait_pending_resolver: Option<WaitPendingResolver>, // default None
    pub dynamic_name_assigner: Option<DynamicNameAssigner>, // default None
    pub check_ip: bool,                             // default false
}

/// Fn(&NodeName) -> Result<(), io::Error>, wrapped in Arc for Clone.
pub type WaitPendingResolver = Arc<dyn Fn(&NodeName) -> Result<(), io::Error> + Send + Sync>;
pub type DynamicNameAssigner = Arc<dyn Fn(&str) -> Option<(NodeName, u32)> + Send + Sync>;

pub enum AcceptDecision {
    Accept,                                         // send status = ok
    Refuse,                                         // send status = nok
    AllowSimultaneous,                              // send status = ok_simultaneous
    NotAllowed,                                     // send status = not_allowed
    UpPending,                                      // send status = alive (simultaneous-connect path)
    AlreadyPending,                                 // silent close, no status frame
}
```

The acceptor flow mirrors `connect`: the same handshake state
machine driven in the acceptor direction (per
`dist_util.erl::handshake_other_started` at
`lib/kernel/src/dist_util.erl:202`), the same `DistConnection`
emerges, the same `Adapter` impl applies. The state-machine
sequence is `recv_name` (line 209, detail 741-781 for both old
`'n'` and new `'N'` shapes), `send_status` (line 228, detail
1113-1131), `send_challenge` (line 228, detail 711-723),
`recv_complement` (line 230, detail 966-981 -- a no-op when
the initiator sent the `'N'` packet, which v0.1 requires),
`recv_challenge_reply` (line 236, detail 987-1009; the
challenge-reply digest is verified at line 993 via
`SumA = gen_digest(ChallengeA, Cookie)`), then
`send_challenge_ack` (line 241, detail 731-734). Flag negotiation
is symmetric with the outbound direction.

Status selection follows `dist_util.erl:320-345` (the
`KernelReply` branch of `handshake_other_started`): `Accept`
-> `ok`, `AllowSimultaneous` -> `ok_simultaneous`,
`Refuse` -> `nok`, `NotAllowed` -> `not_allowed`.
`AlreadyPending` writes no status frame at all: it mirrors OTP's
`mark_pending -> already_pending -> ?shutdown(Node)`
(`dist_util.erl:361-364`), a silent socket close where the
initiator observes EOF rather than a status byte. It surfaces as
`AcceptRefused { decision: AlreadyPending, status_write_error: None }`.
Dynamic-name
inbound peers (`DFLAG_NAME_ME`) send only a host string; the
listener calls `dynamic_name_assigner` to choose the full
`name@host` plus creation. The assigned `NodeName` still passes
through the listener predicate before the listener sends OTP's
`named:` status. When no assigner is configured, or the predicate
returns anything other than `Accept`, dynamic-name inbound peers
are rejected with `not_allowed` rather than receiving an invalid
plain `ok`. The default predicate returns `Accept`.

**Simultaneous-connect race resolution** (verified at
`dist_util.erl:320-345`): when this node already has a
pending outbound handshake to the same peer that the peer is
now connecting to inbound, OTP's `net_kernel` decides which
side wins by comparing node names alphabetically and replies
with `ok_pending` (the local outbound wins; tell the inbound
peer `ok_simultaneous`) or `nok_pending` (the peer's outbound
wins; tell the inbound peer `nok` and shut down the local
outbound). v0.1 surfaces `AcceptDecision::AllowSimultaneous`
so a caller running concurrent `connect` and `accept`
against the same peer can wire the race resolution into the
predicate; the predicate sees the inbound `NodeName` and
returns `AllowSimultaneous` if it has its own outbound
in-flight to that name. Callers not running concurrent
connect/accept against the same peer can ignore the variant
and always return `Accept`.

`max_simultaneous_handshakes` bounds the in-flight handshake
count so a flood of incoming connections cannot exhaust the
listener's working memory; reaching the cap surfaces as
`DistBlockingError::TooManyPendingHandshakes` from `accept`. The
bound is a correctness ceiling (per stewardship resilience), not
a DoS-hardening knob.

#### Test-only acceptor: `DistListenerNoEpmd` / `bind_without_epmd`

`DistListenerNoEpmd` is the test variant of `DistListener`: it binds
a TCP listener and accepts inbound connections without registering with
EPMD. Marked `#[doc(hidden)]` -- not part of the production surface.
Used by `erly-node-blocking` and integration tests that manage their
own port discovery.

```text
pub fn bind_without_epmd(
    addr: SocketAddr,
    local: HandshakeIdentity,
    cookie: String,
    options: AcceptOptions,
) -> Result<DistListenerNoEpmd, DistBlockingError>;

pub struct DistListenerNoEpmd { /* opaque */ }

impl DistListenerNoEpmd {
    pub fn accept(&mut self) -> Result<DistConnection, DistBlockingError>;
    pub fn accept_with_timeout(&mut self, timeout: Duration) -> Result<DistConnection, DistBlockingError>;
    pub fn local_addr(&self) -> SocketAddr;
    pub fn epmd_registered_port(&self) -> u16;
    pub fn set_accept_predicate(&mut self, predicate: Box<dyn Fn(&NodeName) -> AcceptDecision + Send + Sync>);
}
```

### Visible-node cluster coordination (`wait_pending_resolver`)

OTP's dist handshake includes a pause point between
`challenge_reply` validation and `challenge_ack` send on the
`up_pending` acceptor path (`dist_util.erl:371-381`,
`wait_pending/1`). OTP blocks there waiting for net_kernel to
confirm the old per-peer connection is dead before allowing the
new connection to signal "ready". Without this pause a cluster
could briefly have two logical connections to the same peer
(split-brain window).

The blocking adapter mirrors this with `AcceptOptions::wait_pending_resolver`:

- **Default (`None`)**: the adapter auto-resolves immediately.
  Correct for single-connection clients (tool builders, analysers)
  but loses the split-brain protection for visible-node cluster
  members.
- **`Some(resolver)`**: the closure is called synchronously inside
  the accept loop with the initiator's `NodeName` before the ack
  is sent. `Ok(())` proceeds; `Err(e)` aborts the handshake with
  `DistBlockingError::WaitPendingRejected { source: e }` -- the
  peer sees the connection close without receiving a `challenge_ack`.

Cluster builders using `AcceptDecision::UpPending` and a shared
listener should supply a resolver that confirms the old per-peer
connection is dead (e.g. calls into the connection registry and
blocks until the old entry is removed) before returning `Ok`.

### `DistConnection::send`

Encodes `msg` via `Connection::send`, queues the resulting
bytes in an internal write buffer, and *attempts* to flush
them to the socket immediately. If the socket would block on
write (write timeout fires), the bytes stay queued and
`send` returns `Ok(())` -- the bytes will flush on the next
`poll` call.

The internal write buffer is bounded by
`options.tick.max_pending_writes_bytes` (default 16 MiB). A
message offered while that many bytes are already queued is
refused with
`DistBlockingError::WriteBufferFull { pending_bytes }`, which
prevents an unconstrained queue when a peer slows down.

The watermark is decided *before* the message reaches the
codec, and compares the already-queued length against the
limit rather than the post-append length. `Connection::send`
assigns atom-cache slots as it encodes and that mutation has
no rollback, so refusing afterwards would advance the outbound
cache for a frame the peer never receives -- an unrecoverable
divergence, since every later `ATOM_CACHE_REF` would resolve
against a table the peer does not have. The consequence of the
pre-append predicate is that the buffer may overshoot the limit
by at most one message, which is also what OTP does:
`erts_dsig_prepare` refuses a `nosuspend` send on the
`ERTS_DE_QFLG_BUSY` flag before the term is encoded, and that
flag is raised post-enqueue by
`qsize >= erts_dist_buf_busy_limit`
(`erts/emulator/beam/dist.c`).

Proactive backpressure surfaces ride on the lifecycle event
stream (see *Lifecycle event stream* below). When the pending-
write buffer crosses `backpressure_warn_pct` (default 50%) of
`max_pending_writes_bytes` on its way up, a
`DistConnectionEvent::BackpressureWarning { pending_bytes,
threshold }` is queued. When it falls back below
`backpressure_recover_pct` (default 25%), a
`DistConnectionEvent::BackpressureRecovered` is queued. The two
thresholds use a hysteresis gap so a connection oscillating
around one watermark does not produce an event storm. Callers
that care to throttle their `send` rate read the lifecycle
stream and watch `pending_write_bytes()`; callers that prefer
the after-the-fact error continue to receive `WriteBufferFull`.

### Send semantics: blocking vs error-on-overflow

The adapter exposes two send shapes to cover the two Rust idioms
its audience reaches for. They share encoding and framing; they
differ only in how they treat a full outbound buffer.

- **`send` (non-blocking).** Encodes, queues, and best-effort
  flushes. When the internal write buffer has already reached
  `max_pending_writes_bytes`, refuses the message with
  `Err(WriteBufferFull { pending_bytes })` before encoding it.
  Suitable for
  event-loop-style callers who want to observe backpressure
  as a typed error and decide their own policy (drop, retry,
  surface to caller). Pairs with the lifecycle stream's
  `BackpressureWarning` / `BackpressureRecovered` events for
  proactive throttling.
- **`send_blocking` (blocking).** Same encoding path, but a
  full buffer is backpressure to wait out rather than an error
  to report: the call loops on a short internal `poll`
  (flushing queued bytes) until the buffer is back under the
  watermark, encodes and queues, then loops again until the
  buffer drains or the supplied `deadline` expires. On expiry
  -- from either loop -- returns
  `Err(Timeout { stage: Write })`; `WriteBufferFull` never
  reaches a `send_blocking` caller. Other I/O failures surface
  through the same variants `send` uses. Suitable for service
  callers who want OTP-faithful "block until peer can
  receive" semantics -- the Rust analogue of `Pid ! Msg`
  suspending the sender process when the dist port is busy.

The OTP equivalent is the `busy_dist_port` mechanism: when the
dist port's outbound buffer crosses `erts_dist_buf_busy_limit`
(see `~/github/erlang/otp/erts/emulator/beam/dist.c` around the
`ERTS_DE_QFLG_BUSY` flag handling), the BEAM schedules the
sender process out until the port drains. `send_blocking`
mirrors that by blocking the calling thread; backpressure
propagates to the peer via the TCP receive window, which is
the same mechanism `busy_dist_port` ultimately rides on.

### `DistConnection::send_blocking`

Send a `DistMessage`, blocking the calling thread until the
bytes are fully written or `deadline` is reached.

```text
impl DistConnection {
    pub fn send_blocking(
        &mut self,
        msg: DistMessage,
        deadline: Instant,
    ) -> Result<(), DistBlockingError>;
}
```

Returns `Ok(())` once the bytes have been fully flushed to the
socket. Returns `Err(DistBlockingError::Timeout { stage:
TimeoutStage::Write })` if `deadline` expired before flush
completed. Other I/O failures surface through the same variants
`send` uses (`Write { source }`, `Closed`, ...).

Internally, the call waits for room under
`max_pending_writes_bytes`, encodes once, then loops on a short
internal `poll` (capped by `options.tick.poll_interval`) until
the write buffer drains. A full buffer is treated as
backpressure -- the wait continues until there is room or the
deadline fires -- rather than as a permanent failure, so
`WriteBufferFull` is not among the errors this call returns.
That mirrors OTP: `erts_dsig_send` suspends a sender whose
distribution queue is over `+zdbbl` on the `ERTS_DE_QFLG_BUSY`
flag and resumes it once the queue drains
(`erts/emulator/beam/dist.c`); only an explicit `nosuspend`
send is refused outright, which is what `send` does here. Tick
keepalive and inbound event accumulation continue during the
blocking wait; lifecycle events fire as normal and are drained
via `lifecycle_events()` after the call returns.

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
question (`erly-erldist` open question 4) is resolved here:
v0.1 returns `Vec`; the iterator shape is speculative
ergonomics (see Out of scope).

The tick deadline tracking owns two timestamps:
- `last_write_at: Instant` -- bumped on every successful
  flush of non-tick bytes. If
  `now - last_write_at >= tick_interval` and no other writes
  are pending, send a tick frame and bump.
- `last_read_at: Instant` -- bumped on every successful
  non-zero socket read (regardless of whether the bytes
  completed a frame). Mirrors OTP's `send_tick`
  (`dist_util.erl ~1195`) which resets the tick counter when
  the OS-level byte counter advances at all (`RDiff > 0`); a
  peer dripping a large message over a high-latency link keeps
  the OS byte counter moving even though no frame decodes
  yet. `last_event_at` tracks decoded-event activity
  separately for application-layer liveness. If
  `now - last_read_at > net_ticktime` (default 60 s), the
  peer is considered dead. The adapter surfaces this in two
  shapes for either caller style: it queues a
  `DistConnectionEvent::PeerNotResponding` on the lifecycle
  stream *and* returns
  `Err(DistBlockingError::PeerNotResponding)` from the current
  `poll` call. The error preserves the original break-out-of-
  the-loop ergonomic; the lifecycle event lets callers driving
  the connection from a multi-source event loop observe the
  transition without rewriting their error-handling path.

`tick_interval = options.tick.net_ticktime /
options.tick.tick_intensity` (default 60s / 4 = 15s),
matching `dist_util.erl`'s formula.

### `DistConnection::close`

Cleanly closes the connection. Flushes any queued writes
(up to 1 s, as a write / `poll(2)`-for-writable loop against a
deadline -- the socket is non-blocking), then calls
`shutdown(Both)`. Returns `Err` if the flush or shutdown errors. The `Drop` impl calls `close`
and ignores the result (best-effort).

### `DistConnection::into_inner`

Surrenders the live `TcpStream` and `Connection` to the
caller. After this call the `DistConnection` is gone; the
caller is responsible for further reads / writes / ticks.
The socket is handed back in **blocking** mode: the driver
holds it non-blocking, and the restore keeps a caller who reads
the surrendered stream directly from meeting an unannounced
`WouldBlock` on its first read.
Documented as a footgun in the rustdoc; useful for callers
that want to weave the connection into an event loop.

### Re-exports

`EnqueueError` is re-exported alongside `Adapter` / `AsyncAdapter`:
`AsyncAdapter::enqueue` returns `Result<(), EnqueueError<Self::Error>>`,
so anyone implementing the re-exported trait has to be able to name it.
The re-export gate cannot see that class -- it deliberately skips trait
*method* signatures -- and a downstream consumer hit it by having to add
`erly-erldist` as a direct dependency to implement an adapter reached
through the dist client crates.

In addition to the `erly-erldist` protocol types and
`erly_epmd_blocking::AddressFamily`, the crate root re-exports
`NodeDownReason` and `TrafficObserver` (from `erly-erldist`),
`erly_symbols::NodeName`, and the two EPMD types this crate's own
surface carries: `EpmdBlockingError` (sourced by
`DistBlockingError::EpmdLookup`) and `ConnectOptions`, re-exported as
`EpmdConnectOptions`. The alias is forced -- this crate binds
`ConnectOptions` itself, so a bare re-export would be `E0255` -- and it
reads better anyway: the name says which layer's options it is.

### `ConnectOptions`

```text
pub struct ConnectOptions {
    pub epmd: erly_epmd_blocking::ConnectOptions, // for the EPMD port_please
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
    pub backpressure_warn_pct: u8,         // default 50; warning fires above this %
    pub backpressure_recover_pct: u8,      // default 25; recovery fires below this %
    pub clock_source: Option<Arc<dyn ClockSource>>, // default None (uses Instant::now)
}

pub trait ClockSource: Send + Sync {
    fn now(&self) -> Instant;
}
```

The trait is read-only on purpose: `poll` already takes a
`Duration` timeout and does its own deadline arithmetic against
`now()`, so a deterministic test advances a `TestClock`'s
internal timestamp between `poll` calls (each `poll` returns
immediately when no socket bytes are pending) rather than
sleeping. There is no `fn sleep(&self, _: Duration)` because
the adapter never *blocks* on the clock -- it computes
deadlines and reads from the socket with a short inner timeout
capped by `poll_interval`. Real-time tests use the default
(`None` -> `Instant::now()`) with short tick / ticktime
configurations; deterministic tests pin a `TestClock` and
advance manually. This matches the testing precedent
established in `erly-epmd-blocking` (the EPMD adapter takes
a timeout but no clock, since EPMD transactions are one-shot)
and is verified ergonomic against the test plan in
*Definition of done*.

`AddressFamily` is re-exported from `erly-epmd-blocking`.
`address` is the peer's IP if pre-resolved (skips DNS).
`epmd` is passed through to the EPMD lookup; callers
typically use `erly_epmd_blocking::ConnectOptions::default()`
or `from_env()`.

`net_ticktime` and `tick_intensity` mirror OTP's
`net_kernel`'s configuration; the defaults match the OTP
defaults. `tick_intensity` must be in `4..=1000` per
`dist_util.erl`'s spec; values outside the range surface as
`DistBlockingError::InvalidTickConfig` from `connect`.

`backpressure_warn_pct` must be in `1..=99` and strictly greater
than `backpressure_recover_pct`; misordering surfaces as
`DistBlockingError::InvalidTickConfig`. The hysteresis gap
prevents event flapping near a single watermark.

`clock_source` is the pluggable time source. The default `None`
falls back to `Instant::now()`. A `Some(Arc<dyn ClockSource>)`
routes every tick-deadline and backpressure-timestamp read
through the supplied source, making the tick logic
deterministically testable without sleeping on real wall-clock
time. The adapter does not retain any wall-clock dependency in
its hot path beyond `clock_source.as_ref().map(|c|
c.now()).unwrap_or_else(Instant::now)`.

### Live net-ticktime changes

`TickConfig::net_ticktime` is the *initial* value, not a frozen
one. `DistConnection::set_net_ticktime` (and
`BlockingDistState::set_net_ticktime` underneath it) changes it on
an established connection; the next `poll` iteration reads the new
value for its tick decision, its `select(2)` slice, and its
dead-peer deadline. `tick_intensity` is preserved, exactly as
OTP's `net_kernel:set_net_ticktime/2` does ("We need to preserve
tick intensity and net tick time needs to be a multiple of tick
intensity...").

The change is refused with `InvalidTickConfig` when the derived
interval would fall under 1 ms. That is OTP's own floor seen from
the other side: `net_kernel` clamps a requested ticktime below the
intensity to `{I, 1}` -- "Max 1 tick per millisecond implies that
minimum net tick time equals intensity". Erly refuses instead of
clamping so a caller implementing `set_net_ticktime/2` learns its
request was not honoured.

**The not-responding deadline is rescaled, not recomputed.** OTP's
dead-peer detection is count-based: `dist_util:send_tick/2` keeps a
`#tick{tick, ticked}` pair and returns `{error, not_responding}`
only after `tick_intensity` consecutive tick events with no advance
in the OS-level read counter. A ticktime change never touches that
count -- `net_kernel` messages only the *ticker* process and never
notifies the connection owner -- so a peer that has missed `k` of
`intensity` ticks still gets `intensity - k` more tick periods, at
the new period, before it dies. This crate's deadline is the
continuous analogue of that count, so the faithful translation of
"the count survives the change" is "the fraction of the deadline
already consumed survives the change": the remaining time scales by
`new / old`. Recomputing the deadline as `last_read_at +
net_ticktime` would declare a healthy connection dead the instant a
caller shortened the ticktime past its current silence -- something
OTP cannot do.

That is why `BlockingDistState` carries `not_responding_at`
alongside `last_read_at`. The latter is an observation (when bytes
last arrived); the former is the decision deadline, a function of
both that observation and the ticktime history. They coincide
except after a live ticktime change.

What is *not* here is OTP's transition protocol. Rounding the
requested ticktime up to a multiple of the intensity, running an
aux ticker at the faster of the two intervals for the transition
period so the peer never sees a gap longer than the old one,
deferring a *shortening* to the end of that period, and answering
`{ongoing_change_to, T}` meanwhile are all fleet-level concerns and
belong to the caller driving many connections. This crate supplies
the two primitives that protocol needs: the setter, and
`health_check` as the on-demand tick.

### Lifecycle event stream

`DistConnection::poll` returns protocol-level `DistEvent`s as
before. Lifecycle transitions -- handshake / tick / backpressure
/ peer-state -- ride on a separate queue, drained via
`DistConnection::lifecycle_events()`. Keeping the two streams
distinct preserves the state-machine event surface
(`erly-erldist` owns `DistEvent`; lifecycle is an adapter
concern) and gives callers a single place to look for "what
happened to my connection" regardless of whether the cause was
on the wire.

```text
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
```

`HandshakeBegin` / `HandshakeComplete` fire once during
`connect` or `accept`. `TickSent` / `TickReceived` fire each
keepalive cycle (`tick_intensity` per `net_ticktime`).
`BackpressureWarning` / `BackpressureRecovered` follow the
hysteresis rule described above. `PeerNotResponding` is the
lifecycle twin of the `Err(PeerNotResponding)` return.
`PeerClosed` fires when the peer sends TCP FIN (clean close),
carrying `NodeDownReason::ConnectionClosed` per ADR 0026;
`Closed` fires when the adapter itself transitions to the
closed state. Events accumulate in a bounded internal queue;
`lifecycle_events()` drains and returns them as a `Vec`. The
queue is bounded by 4096 entries -- overflow drops oldest with
a `BackpressureWarning`-shaped diagnostic (a future revision
may expose a richer drop counter, but at v0.1 the queue is
sized so realistic workloads never approach the cap).

### `DistConnection::health_check`

A round-trip probe for "is this connection still working." The
adapter encodes a minimal `erlang:node()` RPC via the canonical
rex path -- the same wire shape `erly-rpc::Rpc::call` produces
-- waits up to `timeout` for the reply, and returns the observed
round-trip duration.

```text
impl DistConnection {
    pub fn health_check(&mut self, timeout: Duration) -> Result<Duration, DistBlockingError>;
}
```

The probe uses an internal one-shot alias (`[alias|Mref]` tag);
it does *not* require the caller to construct a `erly-rpc::Rpc`
instance, and it does *not* interfere with other in-flight RPCs
the caller is driving through `send` / `poll`. The reply is
matched against that alias: an inbound message that is not the
probe's own reply is ignored and the probe keeps waiting, so
unrelated traffic does not read as success. A reply addressed to
our alias counts as alive regardless of its payload. No matching
reply within the budget surfaces as `DistBlockingError::Timeout
{ stage: HealthCheck }`; a `Closed` event as the corresponding
channel-down error.

The probe targets `erlang:node/0` over the legacy
`rex`-`RegSend` path rather than the modern `erpc:call` /
`SPAWN_REQUEST` path. The legacy `RegSend` -> `{$gen_call,
{From, Tag}, {call, M, F, A, _}}` shape works against any peer
in the supported OTP range (23+); `erpc` requires `DFLAG_SPAWN`
to be negotiated, which the v0.1 default flag set asserts but
a peer can clear. Choosing `RegSend` to `rex` keeps
`health_check` working in both worlds. The probe is
intentionally lightweight: `erlang:node/0` returns the peer's
own node name and exercises no application code, so the
round-trip measures wire latency plus rex-loop scheduling,
not caller-visible BIF cost. Callers wanting deeper
liveness checks (specific application processes up,
supervisor tree healthy) build them on top of `erly-rpc`.

### `DistConnection::stats`

A snapshot of cumulative counters for long-running callers
that want to surface throughput, idle time, or queue depth in
their own observability surface.

```text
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
    pub negotiated_flags: erly_erldist::DFlags,
    pub atom_cache: Option<erly_erldist::AtomCacheStats>,
}

impl DistConnection {
    pub fn stats(&self) -> DistConnectionStats;
}
```

Counters are incremented in the same code paths that produce
the corresponding lifecycle events. `messages_sent` /
`messages_received` count `DistMessage`-level units, not bytes;
`bytes_sent` / `bytes_received` count the socket-level totals
including framing overhead. `last_event_at` is the timestamp of
the most recent inbound event (tick or message) read through
the configured `ClockSource`. `current_pending_write_bytes`
duplicates `pending_write_bytes()` so callers grabbing a
single snapshot do not have to coordinate two reads.
`negotiated_flags` mirrors `DistConnection::negotiated_flags()`
so a single `stats()` snapshot carries the connection's
capability shape alongside its throughput counters --
diagnostic agents grading whether `DFLAG_DIST_HDR_ATOM_CACHE`
engaged on a given peer do not need to coordinate two reads.
`atom_cache` is `Some(stats)` when the cache is engaged for
this connection (peer also asserted the flag) and `None`
otherwise; the inner `AtomCacheStats` comes from
`erly-erldist::Connection::atom_cache_stats()`.

### `DistBlockingError`

Wraps `erly-erldist::DistError` and `erly-epmd-blocking::
EpmdBlockingError` for the upstream errors, plus its own I/O
and lifecycle variants. No `panic!` on user input; no
`unwrap` outside tests.

```text
pub enum DistBlockingError {
    EpmdLookup { source: erly_epmd_blocking::EpmdBlockingError },
    EpmdRegister { source: erly_epmd_blocking::EpmdBlockingError },
    PeerNotRegistered { name: String },
    Resolve { host: String, source: io::Error },
    NoAddress { host: String, family: AddressFamily },
    Connect { addr: SocketAddr, source: io::Error },
    Bind { addr: SocketAddr, source: io::Error },
    Accept { source: io::Error },
    SocketOption { option: &'static str, source: io::Error },
    Write { source: io::Error },
    Read { source: io::Error },
    Timeout { stage: TimeoutStage },
    ClosedDuringHandshake { reason: erly_erldist::CloseReason },
    AuthFailed { stage: erly_erldist::AuthStage },
    CookieNotLatin1 { codepoint: u32 },
    PeerVersionTooOld { peer_supports: Option<u16> },
    MissingMandatoryFlags { missing: erly_erldist::DFlags },
    EncodeOnSend { source: erly_erldist::DistError },
    DecodeAfterHandshake { source: erly_erldist::DistError },
    WriteBufferFull { pending_bytes: usize },
    PeerNotResponding,
    InvalidTickConfig { reason: &'static str },
    Closed,
    TooManyPendingHandshakes { limit: u32 },
    HealthCheckMismatch,
    AcceptRefused {
        peer: Option<NodeName>,
        decision: AcceptDecision,
        status_write_error: Option<io::Error>,
    },
    PeerStatusNok,
    PeerStatusNotAllowed,
    ConnectionAliveDeclined,
    HandshakeFrameTooLarge { len: usize, max: usize },
    PeerAbortedAlive,
    BadAliveReply { got: Vec<u8> },
    UnknownPeerStatus { status: Vec<u8> },
    WaitPendingRejected { source: io::Error },
    HandshakeFrameMalformed { frame: &'static str, reason: &'static str },
    PeerOutsideLocalSubnet { peer: IpAddr },
}
```

`SocketOption` carries `"nodelay"` or `"nonblocking"` -- the two
socket options a distribution connection cannot do without.
`nodelay` is in OTP's forced option set
(`inet_tcp_dist.erl:143`, re-applied per connection by
`f_setopts_pre_nodeup` at `inet_tcp_dist.erl:110-116`) and a
failure shuts the connection down there with
`{f_setopts_pre_nodeup_failed, Error}` (`dist_util.erl:542`);
`nonblocking` is the mode the whole steady-state driver is
written against. Both used to be discarded with `.ok()`. The
error is per-connection, not per-listener: it leaves
`accept_with_timeout` the way `AuthFailed` and
`PeerOutsideLocalSubnet` already do and the caller keeps
accepting, which is OTP's scope too -- `?shutdown2` ends only
the spawned `do_accept` process while `accept_loop` carries on
(`inet_tcp_dist.erl:297-302,339`).

`CookieNotLatin1` separates the bad-cookie path
(`gen_digest/2` returns `{error, bad_cookie}` when a codepoint
exceeds U+00FF) from the digest-mismatch path
(`recv_challenge_reply_failed`). Validation runs once at
handshake entry; `compute_digest` then trusts a validated cookie
and is infallible w.r.t. encoding.

`HandshakeFrameMalformed` surfaces from
`run_manual_acceptor_handshake_inner` when the send_name body
is truncated, declares an out-of-range name length, or carries
non-UTF-8 in the peer-name slot. Mirrors OTP's
`dist_util.erl:773-794` `?shutdown({name, Data})` rather than
fabricating an `unknown@unknown` peer identity.

`HandshakeFrameTooLarge` also surfaces from the local frame
encoders (`encode_status_frame`, `build_send_challenge_frame`)
when an outbound body would exceed the wire's `u16` length
prefix. In-tree callers stay well under the cap; the check
hardens the adapter boundary against future direct callers.

`PeerStatusNok`, `PeerStatusNotAllowed`, `ConnectionAliveDeclined`,
`PeerAbortedAlive`, `BadAliveReply`, and `UnknownPeerStatus`
surface the typed `DistError` variants for handshake-status
rejections so callers can match them without digging through
`CloseReason`. `WaitPendingRejected` carries the resolver
closure's error from the up_pending path. `EncodeOnSend` wraps a
`DistError` surfaced by `Connection::send` (encoded frame
exceeds `u32::MAX` bytes, or the message requires a
non-negotiated capability flag).

`TimeoutStage` extends the EPMD adapter's three-variant enum
with handshake plus probe stages: `Connect`, `Write`, `Read`,
`HandshakeWrite`, `HandshakeRead`, `AcceptHandshakeWrite`,
`AcceptHandshakeRead`, `HealthCheck`. Distinct enums per crate
keep the crate-boundary clean.

`PeerNotResponding` fires when the deadline at
`last_read_at + net_ticktime` is exceeded. It surfaces both as
a typed `Err` return from `poll` (preserving the existing
break-out-of-the-loop ergonomic) and as a
`DistConnectionEvent::PeerNotResponding` on the lifecycle stream.
The dual surface lets event-loop-driven and error-driven
callers each observe the transition through their preferred
shape.

`TooManyPendingHandshakes`, `Bind`, `Accept`, `EpmdRegister`,
and `AcceptRefused` are acceptor-side variants. `AcceptRefused`
fires when the caller's accept-predicate returns `Refuse`,
`NotAllowed`, or `AlreadyPending` for an inbound peer; `peer` is
populated only when the peer node name was parsed before refusal.
For `Refuse` / `NotAllowed` the adapter drives the protocol-level
`send_status` exchange before surfacing the error, so the peer
learns of the refusal cleanly; for `AlreadyPending` the socket is
dropped silently with no status frame (`status_write_error` is
`None`), mirroring OTP's `already_pending -> ?shutdown(Node)`.
`HealthCheckMismatch` is retained defensively for a malformed
frame on the probe's reply slot; in practice `poll` converts
that to `Closed` first, and `health_check` ignores non-matching
messages rather than failing on them, so the variant is
effectively unreachable today (see Open question 4).

## Out of scope

### Out of domain

Permanent, principled scope cuts. A future release of this
crate does not pick these up.

- **Async runtimes.** `tokio`, `async-std`, `mio`, `socket2`
  are banned. A `erly-erldist-tokio` adapter crate is a
  focused crate with clear shape and purpose; per ADR 0003
  it is a separate crate that needs its own scope doc, not
  a feature flag on this one. This crate stays std-only.
- **TLS.** OTP supports TLS dist via `inet_tls_dist` plus
  the `ssl` app. That is a different protocol family
  layered over TCP, not a variant of this one. The sibling
  adapter `erly-erldist-tls-blocking` owns that surface and
  carries its own scope doc; out of domain here so this
  crate stays focused on plaintext dist.
- **Reconnection / retry policy.** A connection is a
  `Result`; the caller decides whether to reconnect.
  Hardcoding policy here would force it on every caller.
  Pool-level reconnection lives in `erly-dist-pool-blocking` -- see
  its scope doc.
- **Connection pooling.** Reusing a `DistConnection` across
  many RPCs is in-domain here (one connection, many `send`
  calls). Multiplexing many connections across many peers
  with eviction / refresh / retry policy is `erly-dist-pool-blocking`'s
  job; see that scope doc.
- **Cluster membership / node monitoring fanout.**
  "Subscribe to nodes joining and leaving" is `erly-cluster`
  (phase 5) territory built atop multiple `DistConnection`s.
- **Salsa, async, logging.** Sans-io is the rule for
  protocol crates; adapter crates own the I/O but do not
  log.
- **DoS hardening.** Per stewardship trust model, protocol
  crates trust authenticated peers (cookie-based) for the
  protocol's claims about identity and framing. We bound
  frame sizes via the state machine's caps; we do not
  harden against attacker-tuned dist impersonators.
- **Codec round-trip property tests.** The adapter adds no
  codec logic; sans-io round-trips belong in `erly-erldist`,
  which has a shipped proptest suite covering all 19
  `DistMessage` variants. This crate's correctness is pinned
  by its real-OTP integration test (ADR 0016 adapter-crate
  oracle carve-out).

### Speculative ergonomics (wait for a caller)

Sugar layered on an already-complete functional surface. The
adapter's functional surface (connect, send, poll, close,
health_check, stats, lifecycle events) is complete; these wait
for a caller to justify their shape.

- **`DistConnection: Sync`** (concurrent `send` from
  multiple threads). v0.1 ships `DistConnection: !Sync`
  intentionally -- see the design-choices note. The right
  shape for adding `Sync` (one `Mutex` vs separate send/recv
  halves vs a small command-channel) depends on the caller
  profile. Callers needing concurrent send today wrap with
  their own `Mutex<DistConnection>` in five lines.
- **Iterator-return for `poll`.** v0.1 returns
  `Vec<DistEvent>`, resolving `erly-erldist` Open Q4 in
  the affirmative for v0.1 (Vec). An `Iterator<Item =
  DistEvent>` shape avoids per-call allocation; revisit if
  the warm-path benchmark shows the allocation cost matters
  on a real workload.
- **Post-handshake `DistBlockingError` variant consolidation.**
  The post-handshake error shapes (`PeerNotResponding`,
  `Read`, `Write`, `DecodeAfterHandshake`) each carry a
  typed source and serve discrimination at the call site.
  The `DistEvent::Closed` reason-payload half is done (ADR
  0026); the variant-collapse on the error side was
  deliberately not done. Revisit if a caller surfaces real
  friction from the variant count (e.g. exhaustive matches
  that grew unwieldy).

### Deferred (with engineering reason)

In-domain features a tool builder would reasonably expect,
deferred for concrete engineering reasons.

- **`DistConnectionEvent::PeerDegraded`** for connections
  that tick but have poor RTT. The current set carries
  `BackpressureWarning` for queue depth and
  `PeerNotResponding` for missed ticks, but a peer that
  ticks fine yet has measured ms-level latency is invisible
  to a caller driving auto-failover. Engineering reason:
  surfacing this needs a rolling-RTT estimator (EWMA or
  similar) and a threshold the operator can tune; the right
  default depends on a deployment profile we have not
  measured. Tool-builder case: cluster control planes
  picking a "primary" connection out of a redundant set
  would reach for this. The minimal v0.1 alternative is
  `health_check`-on-demand, which the surface already
  provides.
- **Acceptor-side real-OTP integration test.** The
  `tests/realotp.rs` acceptor half (OTP node initiates
  `net_kernel:connect_node/1` against our `DistListener`) is
  not yet scripted; when added it will self-skip via inline
  toolchain checks (project discipline: no `#[ignore]`-gating).
  Engineering reason: scheduling the integration test run
  against a live OTP acceptor path needs the multi-OTP CI
  matrix to exercise the simultaneous-connect race; the
  initiator half is already live.
- **realotp test migration to `OtpFixture`.** The integration
  tests predate `OtpFixture` and use a hand-rolled erl spawn +
  `thread::sleep(500ms)` readiness probe. `erly-erldist-blocking`
  sits below `erly-otp-harness` in the layer DAG, so the harness
  cannot be used directly; readiness probing would need an inline
  EPMD-poll-until-alive helper. Engineering reason: the layer
  constraint (adapter below harness) blocks direct reuse;
  resolving it needs a decision on whether to duplicate the
  helper or relax the layer constraint via a dedicated sub-crate.

## Definition of done for v0.1

- The `connect` and `bind` entry points, `DistConnection`
  (with `send`, `send_blocking`, `poll`, `peer`,
  `negotiated_flags`, `close`, `into_inner`,
  `lifecycle_events`, `pending_write_bytes`,
  `health_check`, `stats`, `Drop`),
  `DistListener` (with `accept`, `accept_with_timeout`,
  `local_addr`, `epmd_registered_port`,
  `set_accept_predicate`), `ConnectOptions`,
  `AcceptOptions`, `TickConfig`, `ClockSource`,
  `DistConnectionEvent`, `DistConnectionStats`,
  `AcceptDecision`, and `DistBlockingError` implemented per
  the surface above. No `unsafe`, no `panic!` on user
  input, no `unwrap` in non-test code.
- `connect` performs EPMD lookup via
  `erly-epmd-blocking::port_please`, TCP connect, and
  the full initiator handshake, returning a fully
  established `DistConnection` ready for `send` / `poll`.
- `bind` registers with EPMD via
  `erly-epmd-blocking::register_node`, then `accept`
  drives the acceptor handshake per
  `dist_util.erl::handshake_other_started` and returns a
  `DistConnection` indistinguishable from the initiator
  shape.
- Tick keepalive: `poll` sends a tick frame when
  `now - last_write_at >= tick_interval`. Dead-peer
  detection: `poll` returns
  `Err(DistBlockingError::PeerNotResponding)` when
  `now - last_read_at > net_ticktime`.
- Write coalescing: bytes from `Connection::send` queue
  in an internal buffer; `poll` flushes opportunistically.
  The buffer is bounded by
  `TickConfig::max_pending_writes_bytes`; a message offered
  once that many bytes are queued is refused, before it is
  encoded, with `WriteBufferFull`.
- `Drop` calls `close`; errors are swallowed.
- Layer 5 entry in `crates/xtask/src/main.rs::layer_map`
  (depends on `erly-symbols`, `erly-erldist`,
  `erly-epmd-blocking`). All five gates green:
  `cargo build --workspace`, `cargo clippy --workspace
  --all-targets -- -D warnings`, `cargo test
  --workspace`, `cargo fmt --check --all`,
  `cargo xtask check-layers`.
- Real-OTP integration test at
  `crates/erly-erldist-blocking/tests/realotp.rs`:
  self-skips via inline `epmd`/`erl` availability checks
  when the OTP toolchain is absent; runs by default when
  present (project discipline, no `#[ignore]`-gating).
  Initiator half: performs `connect`, sends a `RegSend`
  to `rex` (a minimal `rpc:call`-shaped envelope),
  receives the reply, asserts shape. The test owns the
  daemon and node lifecycle via RAII guards. Acceptor
  half is not yet scripted (deferred; see Out of scope,
  Deferred). The integration test is the live differential
  per ADR 0016 (adapter-crate oracle carve-out).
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
    and the caller keeps queueing.
  - A refused `send` leaves the outbound atom cache
    untouched: the cache stats do not move, and the refused
    message re-encodes byte-identically to what a connection
    that never saw the refusal would emit.
  - A `send_blocking` held at the watermark by a transport
    that never drains times out without touching the outbound
    atom cache.
  - `send_blocking` succeeds within a short deadline
    when the buffer is empty (harness drains promptly;
    the call returns `Ok(())` well before the deadline).
  - `send_blocking` returns `Timeout { stage: Write }`
    when the peer never reads (scripted harness pauses
    reads for the full deadline; the call blocks then
    surfaces the typed timeout).
  - `send_blocking` succeeds when the peer eventually
    drains (scripted harness pauses reads then resumes
    before the deadline; the call returns `Ok(())` after
    the buffer drains).
  - `close` flushes pending writes and shuts down
    cleanly.
  - `Drop` shuts down without panicking on a connection
    whose peer already closed.
  - Acceptor handshake: `bind` + `accept` against an
    in-process initiator-shaped harness that emits the
    canonical inbound bytes; verifies status / challenge
    / reply / ack sequence and that the resulting
    `DistConnection` carries the expected `peer()` and
    `negotiated_flags()`.
  - Accept predicate: harness initiates with a `NodeName`
    the caller's predicate refuses; the adapter sends
    `status = nok` and surfaces
    `AcceptRefused { peer: Some(peer), decision: Refuse }` without
    establishing the connection. Repeat for `NotAllowed`
    and `AllowSimultaneous`.
  - `TooManyPendingHandshakes`: harness opens
    `max_simultaneous_handshakes + 1` connections without
    completing them; the cap is enforced.
  - Lifecycle events: each `DistConnectionEvent` variant
    (`HandshakeBegin`, `HandshakeComplete`, `TickSent`,
    `TickReceived`, `BackpressureWarning`,
    `BackpressureRecovered`, `PeerNotResponding`,
    `PeerClosed`, `Closed`) fires in the constructed
    scenario; the lifecycle queue is independent of the
    `DistEvent` stream.
  - Backpressure thresholds: scripted slow peer that
    paces reads; warning fires above
    `backpressure_warn_pct`, recovery below
    `backpressure_recover_pct`, and the hysteresis gap
    prevents flapping when the queue depth oscillates
    around a single watermark.
  - `ClockSource`: a `TestClock` impl pinned at a known
    timestamp drives `tick_interval` and `net_ticktime`
    deterministically without real-time sleeps; the test
    advances the clock manually and verifies tick / dead-
    peer transitions fire at the expected boundaries.
  - `health_check`: round-trip against the harness
    completing in well under `timeout` returns
    `Ok(rtt)`; harness that drops the probe returns
    `Err(Timeout { stage: HealthCheck })`; a peer that
    closes returns the channel-down error. A non-matching
    inbound message is ignored (the probe waits for its own
    alias-matched reply). The reply matching is also exercised
    end-to-end against a live OTP node in `tests/realotp.rs`.
  - `stats` accuracy: scripted scenario sends N messages,
    receives M, observes K ticks; `stats()` returns the
    expected counts; `connected_at` is set at handshake
    completion; `last_event_at` updates on each inbound
    event; `current_pending_write_bytes` matches the
    independent `pending_write_bytes()` accessor.
- Per-`DistBlockingError` variant unit test asserting
  the specific typed error fires for the constructed
  scenario.
- Scope-doc Status set to `ready` (Release: v0.1) and
  the per-crate at-a-glance row in `02-roadmap.md`
  flipped to `ready (v0.1)`.

## Performance budget

- Workload split, mirroring `erly-erldist`'s:
  - **Cold path.** `connect`. One per peer; the budget
    is dominated by the round-trip latency of the EPMD
    lookup plus the handshake's five wire messages.
    Sub-second on a LAN.
  - **Warm path.** `send` plus `poll` for steady-state
    RPC traffic. Per-message overhead is bounded by the
    state-machine's encode/decode cost (5 microseconds
    per `Send` carrying 100 bytes per the
    `erly-erldist` budget) plus the syscall pair
    (write + read).
- **Allocation.** Read buffer is reused across `poll`
  calls. The write buffer is reused across `send` calls,
  and successful partial writes advance its prefix without
  shifting the queued suffix. The
  `Vec<DistEvent>` returned by `poll` is fresh per call
  -- the iterator-return shape is speculative ergonomics
  (see Out of scope) revisited if profiling shows the
  per-call allocation cost matters.
- **Benchmarks.** Deferred for v0.1, matching the
  format-crate and protocol-crate pattern (ADR 0015). A
  Criterion target at
  `crates/erly-erldist-blocking/benches/throughput.rs`
  with three input sizes: a single small `RegSend`, a
  thousand small `RegSend`s in a tight loop (warm-path
  steady state), and one large-`Term` `RegSend`
  (allocation pressure).

## Test strategy

- **Unit tests against an in-process scripted-dist
  harness.** `tests/unit.rs` spawns a `TcpListener` in a
  thread and drives the handshake byte-by-byte for each
  scenario. The harness assembles frames synthetically
  using `frame()`, `build_send_challenge()`,
  `build_challenge_ack()`, and `build_status()` helpers
  that mirror the OTP wire layout; it does not replay
  captured fixtures.
- **Per-error unit tests.** One test per
  `DistBlockingError` variant. EPMD-side errors are
  exercised by pointing the EPMD `ConnectOptions` at a
  closed port; dist-side errors by feeding the harness
  malformed bytes; lifecycle errors by manipulating the
  harness timing.
- **Real-OTP integration test (ADR 0016 adapter
  posture).** `tests/realotp.rs` -- self-skips via
  inline `epmd`/`erl` availability checks when the OTP
  toolchain is absent; runs by default when present (no
  `#[ignore]`-gating). Starts a real `epmd` daemon plus
  a real OTP node, performs `connect`, runs an
  `rpc:call`-equivalent `RegSend` round-trip, verifies
  the reply matches. The test owns both processes via
  RAII; pins the essential live-differential
  behaviour. Combined with `phase 4 item 21`'s
  cross-adapter test (this scope doc declares the
  per-crate test; the cross-adapter integration is its
  own deliverable).
- **Deterministic tick timing via the injected
  `ClockSource`.** Every tick-cadence and dead-peer assertion
  drives a `FakeClock` rather than sleeping, so the live
  net-ticktime tests (`set_net_ticktime_moves_the_poll_loop_onto_
  the_new_cadence`, `shortening_the_ticktime_rescales_the_
  deadline_instead_of_killing_the_peer`) assert exact deadline
  instants and exact tick counts with no wall-clock race.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle
  carve-out), adapters do not commit oracle TOMLs -- the
  wire-format oracle lives in `erly-erldist`. The
  integration test is the live differential.

## Runtime stance

`std::net` only. No async, no `tokio` /
`async-std` / `mio` / `socket2`. No salsa, no logging.
`Send + 'static` value types where useful;
`DistConnection` is `Send + Sync`: the caller can move it
between threads, and the type can live behind an
`Arc<Mutex<DistConnection>>`. The driver methods still take
`&mut self`, so concurrent calls to `send` and `poll` require
caller-owned synchronization around the value.

The adapter does **not** spawn threads internally. The
caller drives the connection via `poll` from whichever
thread they prefer -- typically the caller's main
event loop or a dedicated reader thread. This matches
the "blocking adapter" expectation: the caller owns
the threading model.

## Open questions

The iterator-return, error-variant-consolidation, and Sync-
shape items are in *Speculative ergonomics* above. The
acceptor-side integration test and the `OtpFixture` migration
are in *Deferred* above. Resolved questions are removed
rather than kept for history.

## Notes on design choices

Five design decisions, surfaced because the
alternatives are tempting:

- **Single-threaded `poll`-driven adapter, not a
  background-thread + channels shape.** A thread that
  reads + writes + ticks behind an `mpsc::Receiver` is
  ergonomic for some callers, but it forces a
  threading model on every caller (one thread per
  connection minimum) and adds shutdown / panic-handling
  complexity that does not earn its keep at this layer.
  The `poll(timeout)` shape is what `quinn`, `h2`, and
  `rustls`'s sync wrappers use; callers that want a
  thread wrap the loop themselves in 5 lines. Mirrors
  OTP's gen_server-per-connection loop philosophically
  (the gen_server *is* a thread; the caller wrapping
  this adapter in a thread is the same shape).
- **`connect` does the EPMD lookup automatically.** A
  variant `connect_to_addr(local, peer_addr, cookie,
  options)` that skips EPMD is tempting (some callers
  know the port a priori). v0.1 omits it because the
  EPMD lookup is the standard path and a one-line wrap
  is straightforward when needed (`port_please` ->
  build `peer_addr` -> connect). An additive variant
  without EPMD is speculative ergonomics until a caller
  shows the one-line wrap is insufficient.
- **`DistConnection: !Sync`.** Permitting concurrent
  `send` + `poll` from different threads would require
  a `Mutex` around the internal buffer plus a
  re-thinking of `poll`'s coalescing semantics. v0.1
  declines; callers wanting that shape wrap with a
  `Mutex<DistConnection>` or build a thread-per-connection
  shim. The complexity savings here are real.
- **Tick configuration via `TickConfig` struct, not
  individual builders.** Mirrors `ConnectOptions` style;
  callers set fields directly. The defaults match
  OTP's defaults so the typical caller writes
  `TickConfig::default()` and never touches the fields.
- **Two send shapes (`send` and `send_blocking`), not a
  single unified one.** Collapsing to one method with a
  `BackpressurePolicy` enum (Error / BlockUntil(deadline))
  is tempting -- one entry point, one place to extend.
  v0.1 ships both as distinct methods because the two
  call shapes have different ergonomics: event-loop
  callers want the bare `send` shape that fits a
  `match` arm; service callers want a `send_blocking`
  call site that reads as "send this and wait." A single
  method with a sentinel `BlockingPolicy::None` for the
  non-blocking case forces every event-loop caller to
  carry the policy argument they never use. The two
  methods share the encoding path internally; the
  duplication is at the call site, where readability
  wins. Mirrors the OTP split: the language-level
  `Pid ! Msg` (suspends on `busy_dist_port`) versus
  `erlang:send/3` with `[noconnect, nosuspend]` (returns
  `nosuspend` instead of blocking).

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
is the place where this crate, `erly-epmd-blocking`,
and `erly-rpc` are wired together against a real OTP
node end-to-end. That test lives outside this crate's
`tests/` directory because it spans multiple crates;
its precise location is decided in phase 4 item 21's
deliverable.
