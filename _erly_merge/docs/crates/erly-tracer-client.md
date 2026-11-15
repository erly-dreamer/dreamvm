# erly-tracer-client

Status: ready
Release: v0.1
Layer: 4 (depends on `erly-trace-events` at layer 3)

## What this crate is

A live streaming trace caller for the IP transport variant of
`dbg:trace_client/2,3`. Where `erly-trace-events` reads a
captured trace file from a `&[u8]` slice, this crate reads the
identical wire format from a `Read` source -- typically a
`TcpStream` connected to a remote BEAM node that has called
`dbg:trace_port(ip, Port)` -- and yields the same typed
`TraceEvent` stream.

The two crates share a wire format (the `dbg` Op/Size binary
framing, defined in `dbg.erl:read_term/2`) and a typed event
shape (`erly_trace_events::TraceEvent`). The split exists
because file-mode reading is sans-io while TCP streaming is not;
keeping the file reader sans-io preserves per-ADR 0002 the
flexibility for callers to choose their own I/O strategy
(mmap, read-ahead, async via wrapping the slice reader in a
streaming buffer, etc.) when reading captured files.

Tool builders reach for this crate when they need:

- A live trace receiver against a running BEAM node, without
  spinning up Erlang to drive `dbg:trace_client` from inside
  the BEAM. Useful for CI test-failure trace inspectors, live
  monitoring tools, interactive post-mortem during incidents.
- A typed event stream from the network with the same shape as
  the file reader, so the caller's downstream code is
  unchanged whether the source is a `.trc` file or a TCP
  socket.

This crate is an **adapter crate** (the same shape as
`erly-epmd-blocking` / `erly-erldist-blocking`): the wire
format and event shape are validated by the underlying
sans-io crate's oracle, and this crate's job is to drive
bytes from a `Read` source through that decoder. Per
ADR 0016 (adapter-crate oracle carve-out), this crate does
not own a separate oracle file; the trace-events oracle
covers the wire shape.

The transport is plain `gen_tcp:connect(Host, Port,
[{active, false}, binary])` -- no distribution handshake,
no cookie auth (verified against
`~/github/erlang/otp/lib/runtime_tools/src/dbg.erl:2592`).
That asymmetry vs the distribution protocol is what makes
this crate layer 4 (above trace-events at layer 3) rather
than layer 6 (above erldist-blocking at layer 5).

References:

- `~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`
  (`trace_client/3`, `gen_reader/2` lines 2588-2606,
  `ip_read/2` lines 2730+, `read_term/2` lines 2667-2693
  for the framing).

## Scope

A single crate exposing a generic streaming reader, a TCP
convenience constructor, and a typed `TracerError`.

### Input shape

```text
/// Streaming reader that yields typed `TraceEvent` values
/// from any `Read` source carrying the `dbg` Op/Size frame
/// format. Sans-io at the type level: the source can be a
/// `TcpStream`, a `Cursor<Vec<u8>>`, a `BufReader<File>`, or
/// any other reader.
pub struct TracerClient<R: Read> { /* private */ }

impl<R: Read> TracerClient<R> {
    /// Construct a reader over the given source.
    pub fn new(reader: R) -> Self;

    /// Borrow the underlying reader.
    pub fn get_ref(&self) -> &R;

    /// Mutably borrow the underlying reader.
    pub fn get_mut(&mut self) -> &mut R;

    /// Consume the client and return the underlying reader.
    pub fn into_inner(self) -> R;

    /// Pull the next event from the stream, blocking on the
    /// reader as needed. Returns `Ok(None)` on clean EOF;
    /// `Err(_)` on framing / decode / I/O error.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TracerError>;

    /// Pull an event, preserving partial frames on WouldBlock or
    /// TimedOut so the caller can check its limits and retry.
    pub fn next_event_resumable(&mut self) -> Result<Option<TraceEvent>, TracerError>;
}

impl<R: Read> Iterator for TracerClient<R> {
    type Item = Result<TraceEvent, TracerError>;
    fn next(&mut self) -> Option<Self::Item>;
}

/// Connect to `addr` (typically the IP port from
/// `dbg:trace_port(ip, Port)`) and return a TracerClient
/// reading from the resulting TcpStream.
pub fn connect<A: ToSocketAddrs>(addr: A) -> Result<TracerClient<TcpStream>, TracerError>;

/// Identify WouldBlock and TimedOut as idle read timeouts.
pub fn is_idle_timeout(error: &io::Error) -> bool;

/// Builder for TracerClient<TcpStream> with per-operation timeout control.
/// Obtain via TracerClient::builder().
#[derive(Debug, Default)]
pub struct TracerClientBuilder { /* private */ }

impl TracerClientBuilder {
    pub fn new() -> Self;
    /// connect_timeout: None = OS default.
    pub fn connect_timeout(self, dur: Duration) -> Self;
    /// read_timeout: None = OS default; fires per-read, not per-event.
    pub fn read_timeout(self, dur: Duration) -> Self;
    pub fn connect<A: ToSocketAddrs>(self, addr: A)
        -> Result<TracerClient<TcpStream>, TracerError>;
}

impl TracerClient<TcpStream> {
    pub fn builder() -> TracerClientBuilder;
}
```

The `Iterator` impl wraps `next_event`: it returns
`Some(Err(_))` on error, `Some(Ok(event))` on a successful
event, and `None` on clean EOF. After the iterator yields
`None` or any `Err(_)`, calling `.next()` again will return
`None` (no resync). The same terminal-error rule applies when
calling `next_event` directly: an I/O error may have consumed
part of a header or body, and a decode error has consumed the
whole invalid frame, so a later call returns `Ok(None)` rather
than guessing at a recovery boundary.

`next_event_resumable` retains header and body progress across `WouldBlock`
and `TimedOut` errors. Callers can re-check session limits before
resuming the frame; other errors and clean EOF remain terminal.

### Output shape

The crate re-exports `TraceEvent`, `TraceEventKind`, and
related types from `erly_trace_events`. Callers do not need
to depend on `erly-trace-events` directly; the surface is
self-contained.

### Error type

```text
#[derive(Debug)]
pub enum TracerError {
    /// Read source failure (TCP error, file truncation, ...).
    Io(io::Error),
    /// Frame or event decode error from erly-trace-events.
    Trace(erly_trace_events::TraceError),
    /// Frame Op byte was not 0 (term) or 1 (drop). The
    /// framing has no resync; the stream is unusable after.
    UnknownFrameOp { op: u8 },
    /// The declared frame body size exceeds the hard cap
    /// (64 MiB). A corrupted size field should not cause a
    /// multi-gigabyte allocation.
    OversizedFrame { size: u32 },
}
```

## Out of scope

### Out of domain

- **`active` / `passive` mode toggling.** OTP's gen_tcp has
  active mode for message-style consumption; we use passive
  (`{active, false}`) reads via a `read_full` loop on
  `Read::read` that retries on `Interrupted`. Async callers
  wanting active-mode integration should write their own
  adapter on top.
- **Local file mode.** `dbg:trace_client(file, ...)` reads
  from a captured file; that is `erly-trace-events`'s
  domain, not this crate's. We do not duplicate it; callers
  that want either source choose the right crate.
- **`follow_file` mode.** OTP supports a tail-follow mode for
  in-progress file captures. That is a file-shape adapter
  belonging in `erly-trace-events` (or a sibling crate);
  not the IP transport this crate covers.
- **Driving the server side.** Setting up
  `dbg:trace_port(ip, Port)` on the remote BEAM is the
  caller's job (typically via `erly-rpc` or an Erlang
  escript). This crate is read-only on the client side.
- **TLS / authentication.** `dbg`'s IP transport is plain
  TCP with no auth. If a caller needs encrypted trace
  delivery, they layer TLS in front of the Read source
  themselves. We do not bake TLS in.

### Deferred (with engineering reason)

- **Reconnect / backoff.** If the remote side drops, the
  iterator yields `Err(Io)` and stops. Reconnection is the
  caller's concern today. *Engineering reason:* a backoff
  wrapper is an ergonomics layer, not a completeness gap --
  the base client surfaces a typed `Io` error and stops
  cleanly, so a monitoring tool can compose its own retry
  loop without loss of correctness. The wrapper would
  duplicate per-deployment policy (cap, jitter, give-up) that
  has no OTP-faithful default; the right shape is not obvious
  without a concrete caller.
- **Direct async-`Read` adapter (no `spawn_blocking`).** The
  tokio-side wrapper `erly-trace-tokio` already drives this
  crate from one persistent blocking reader per session,
  satisfying the public async contract without allocating a
  task for each event. A native async-`Read` rewrite would
  duplicate the framing logic this crate owns and add an
  `AsyncRead` dependency. *Engineering reason:* the persistent
  reader removes the hot-path scheduling cost. A second framing
  implementation is not justified.
- **Live integration test against a running BEAM node.** v0.1
  ships unit tests that drive a `TcpListener` in a thread
  and feed bytes from existing erly-trace-events fixtures
  through the framing reader; full live integration with a
  `dbg:trace_port(ip, ...)` server requires spawning an
  Erlang escript and synchronising trace generation with
  the client read. *Engineering reason:* the wire-format
  oracle is already covered by erly-trace-events; the
  delta this crate adds is "buffered framing from a Read
  source," and that is exercised end-to-end via the
  TcpListener test without OTP coupling.

## Definition of done for v0.1

- `TracerClient<R: Read>` struct with `new`, reader accessors,
  `next_event`, and `Iterator` impl.
- `connect(addr) -> Result<TracerClient<TcpStream>, TracerError>`.
- `TracerError` with `Io`, `Trace`, `UnknownFrameOp`, `OversizedFrame` variants.
- Re-exports of `TraceEvent`, `TraceEventKind`, and key
  trace-events types so callers do not need to depend on
  erly-trace-events directly.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- Unit tests:
  - `Cursor<Vec<u8>>` source: feed bytes from an existing
    erly-trace-events fixture (under
    `crates/erly-trace-events/tests/fixtures/`), run our
    reader, assert event count and types match the
    file-mode reader's output for the same bytes.
  - Truncated header / truncated body / oversized frame /
    unknown op cases return the expected error variants.
  - Drop frames (Op==1) surface as `TraceEvent::Drop(N)`.
- Integration test: in-process `TcpListener` on a random
  port, accept one connection, write fixture bytes,
  TracerClient reads from the connected TcpStream, asserts
  events match the slice-mode reader.
- All five gates green.
- Scope-doc Status set to `ready` (Release: v0.1) and
  `02-roadmap.md` row updated from `anticipated` to
  `v0.1 ready`.

## Trust model

The remote side is a BEAM node the user has chosen to
connect to (typically same operator). The same-access caveat
applies: framing errors surface as typed errors, not
panics. Buffer sizing follows the declared frame `Size`; we
cap at a sanity ceiling (64 MiB, named as `MAX_FRAME_BODY`
in the implementation) so a corrupted size field does not
request gigabytes. Above the cap returns
`TracerError::OversizedFrame { size }`.

## Performance budget

- Workload: continuous trace stream with bursts up to
  ~10000 events/sec. The per-event work is dominated by
  ETF decoding and event-tag tuple matching, both
  inherited from erly-trace-events.
- Budget: under 50 microseconds per event for typical
  shapes (call / return / send / recv) on the inherited
  workload. The streaming layer adds two `read_full` calls
  and one `Vec` resize per frame; that overhead is small
  compared to ETF decoding.
- Benchmarks: not earned at v0.1. Same posture as the
  trace-events scope doc.

## Test strategy

- **`tests/framing.rs`** (16 tests). Cursor-based unit tests feeding
  bytes from existing `erly-trace-events` fixtures; per-error-variant
  paths (truncated header, truncated body, oversized frame, unknown
  op, clean EOF at frame boundary, iterator stops after error).
- **`tests/tcp.rs`** (1 test). In-process `TcpListener` integration
  test: spawns a thread on `127.0.0.1:0`, writes fixture bytes, and
  asserts the event stream matches.
- **`tests/timeouts.rs`**. `TracerClientBuilder` connect timeout,
  multi-address fallback, empty resolution, and read timeout
  behavioural assertions.
- **No oracle file.** Per ADR 0016 (adapter-crate oracle carve-out):
  the wire-format oracle is owned by `erly-trace-events`; this crate's
  value-add is buffered framing from a Read source,
  which has no format-decoder bias risk to verify.
- **No fuzz target.** No fuzz infra in the workspace yet.
  The frame format is well-bounded (5-byte header, 64 MiB
  cap, two reachable error paths); the decoder-level fuzz
  coverage is owned by `erly-trace-events`. Fuzz target
  earns its place when workspace-wide infra lands.

## Runtime stance

I/O-allowed (Layer 4): generic over any `Read` source; the
`connect` helper does the TCP plumbing via `std::net`. No
async, no logging, no salsa. `Send + Sync` only when the
underlying `Read` is `Send + Sync` (the generic propagates
the bound). Std-only plus `erly-trace-events`,
`erly-symbols` (re-exports), `erly-etf` (re-exports
through trace-events), and `thiserror`. No `unsafe`, no
panics on user input or socket bytes.

## Open questions

1. **Oversized-frame handling.** When a (corrupted or
   adversarial) header declares `Size = 4 GB`, how do we
   want to surface it? Options: a hard cap returning a
   dedicated error variant, a configurable cap on
   `TracerClient::new`, or "trust the source" (no cap). v0.1
   ships a hard cap at 64 MiB with the dedicated
   `OversizedFrame { size }` variant; the choice can be
   revisited if a real-world trace produces legitimately
   large frames.
2. **Server-side fixture capture.** v0.1 does not commit a
   captured TCP-side recording (we replay file fixtures
   through the Read interface to test framing). If a future
   case needs server-side fixture capture, the xtask
   pattern would mirror `gen-trace-events-fixtures` with an
   Erlang escript that runs `dbg:trace_port(ip, ...)` and
   captures the wire bytes via a small client.
3. **Async wrapper crate.** Resolved in favour of tokio: the
   async wrapper is `erly-trace-tokio`, which drives this
   crate from one persistent blocking reader per session. A
   native async-`Read` adapter (no `spawn_blocking`) remains
   deferred; see *Out of scope*.

## Notes on design choices

- **Generic `Read` rather than concrete `TcpStream`.** Tests
  use `Cursor<Vec<u8>>`, sandboxed deployments may use
  alternative transports (TLS via `rustls::Stream`, Unix
  sockets, file-as-stream). Concrete `connect()` covers
  the common case without forcing every caller through
  TCP.
- **Wire-format duplication, not re-export of erly-trace-events
  framing internals.** The `Frames` iterator in
  erly-trace-events is `&[u8]`-based; we cannot
  point-of-fork it into a `Read`-based version without
  exposing internals. The framing is small (~30 lines)
  and the `dbg.erl:read_term` doc is the authority. ADR
  0008's oracle on erly-trace-events covers wire shape;
  duplicating the framing here is local complexity, not
  global, and the layer rule keeps the duplication
  one-directional.
- **No re-export of `frames()` from this crate.** The
  slice-mode iterator belongs in erly-trace-events;
  callers that want it depend on that crate directly.
  This crate exposes only the streaming surface.
- **Single upstream (erly-trace-events).**
  `erly-trace-events::decode_event(body: &[u8])` is the
  mid-level helper this crate uses to turn a framed body
  into a typed event. The crate has no direct `erly-etf`
  dep; `EtfDecodeError` is re-exported transitively so
  callers matching on `TraceError::Etf(e)` can still
  name the inner type without their own ETF dep.
