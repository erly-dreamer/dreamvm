# rizer-tracer-client

Status: ready
Release: v0.1
Layer: 4 (depends on `rizer-trace-events` at layer 3)

## What this crate is

A live streaming trace consumer for the IP transport variant of
`dbg:trace_client/2,3`. Where `rizer-trace-events` reads a
captured trace file from a `&[u8]` slice, this crate reads the
identical wire format from a `Read` source -- typically a
`TcpStream` connected to a remote BEAM node that has called
`dbg:trace_port(ip, Port)` -- and yields the same typed
`TraceEvent` stream.

The two crates share a wire format (the `dbg` Op/Size binary
framing, defined in `dbg.erl:read_term/2`) and a typed event
shape (`rizer_trace_events::TraceEvent`). The split exists
because file-mode reading is sans-io while TCP streaming is not;
keeping the file reader sans-io preserves per-ADR 0002 the
flexibility for consumers to choose their own I/O strategy
(mmap, read-ahead, async via wrapping the slice reader in a
streaming buffer, etc.) when reading captured files.

Tool builders reach for this crate when they need:

- A live trace receiver against a running BEAM node, without
  spinning up Erlang to drive `dbg:trace_client` from inside
  the BEAM. Useful for CI test-failure trace inspectors, live
  monitoring tools, interactive post-mortem during incidents.
- A typed event stream from the network with the same shape as
  the file reader, so the consumer's downstream code is
  unchanged whether the source is a `.trc` file or a TCP
  socket.

This crate is an **adapter crate** (the same shape as
`rizer-epmd-blocking` / `rizer-erldist-blocking`): the wire
format and event shape are validated by the underlying
sans-io crate's oracle, and this crate's job is to drive
bytes from a `Read` source through that decoder. Per ADR
0008's adapter-crate carve-out (also referenced in
`rizer-epmd-blocking.md`'s test-strategy section), this crate
does not own a separate oracle file; the trace-events oracle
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

    /// Pull the next event from the stream, blocking on the
    /// reader as needed. Returns `Ok(None)` on clean EOF;
    /// `Err(_)` on framing / decode / I/O error.
    pub fn next_event(&mut self) -> Result<Option<TraceEvent>, TracerError>;
}

impl<R: Read> Iterator for TracerClient<R> {
    type Item = Result<TraceEvent, TracerError>;
    fn next(&mut self) -> Option<Self::Item>;
}

/// Connect to `addr` (typically the IP port from
/// `dbg:trace_port(ip, Port)`) and return a TracerClient
/// reading from the resulting TcpStream.
pub fn connect<A: ToSocketAddrs>(addr: A) -> Result<TracerClient<TcpStream>, TracerError>;
```

The `Iterator` impl wraps `next_event`: it returns
`Some(Err(_))` on error, `Some(Ok(event))` on a successful
event, and `None` on clean EOF. After the iterator yields
`None` or any `Err(_)`, calling `.next()` again will return
`None` (no resync).

### Output shape

The crate re-exports `TraceEvent`, `TraceEventKind`, and
related types from `rizer_trace_events`. Consumers do not need
to depend on `rizer-trace-events` directly; the surface is
self-contained.

### Error type

```text
#[derive(Debug)]
pub enum TracerError {
    /// Read source failure (TCP error, file truncation, ...).
    Io(io::Error),
    /// Frame or event decode error from rizer-trace-events.
    Trace(rizer_trace_events::TraceError),
    /// Frame Op byte was not 0 (term) or 1 (drop). The
    /// framing has no resync; the stream is unusable after.
    UnknownFrameOp { op: u8 },
}
```

## Out of scope

### Out of domain

- **`active` / `passive` mode toggling.** OTP's gen_tcp has
  active mode for message-style consumption; we use passive
  (`{active, false}`) reads via `Read::read_exact`. Async
  consumers wanting active-mode integration should write
  their own adapter on top.
- **Local file mode.** `dbg:trace_client(file, ...)` reads
  from a captured file; that is `rizer-trace-events`'s
  domain, not this crate's. We do not duplicate it; consumers
  that want either source choose the right crate.
- **`follow_file` mode.** OTP supports a tail-follow mode for
  in-progress file captures. That is a file-shape adapter
  belonging in `rizer-trace-events` (or a sibling crate);
  not the IP transport this crate covers.
- **Driving the server side.** Setting up
  `dbg:trace_port(ip, Port)` on the remote BEAM is the
  consumer's job (typically via `rizer-rpc` or an Erlang
  escript). This crate is read-only on the client side.
- **TLS / authentication.** `dbg`'s IP transport is plain
  TCP with no auth. If a consumer needs encrypted trace
  delivery, they layer TLS in front of the Read source
  themselves. We do not bake TLS in.

### Deferred (with engineering reason)

- **Connection timeout / keep-alive configuration.** v0.1
  uses default `TcpStream::connect` semantics. Exposing
  `connect_timeout`, `read_timeout`, and `set_keepalive`
  knobs lands when a consumer surfaces a workload that
  needs them. Engineering reason: the default-timeout shape
  is a layered adapter concern; baking knobs in before a
  driving workload risks the wrong shape.
- **Reconnect / backoff.** If the remote side drops, the
  iterator yields `Err(Io)` and stops. Reconnection is the
  consumer's concern. A future helper that wraps a
  `TracerClient` with exponential backoff lands when a
  monitoring tool needs it.
- **Async / tokio adapter.** Per ADR 0002 the protocol
  layer stays sans-io; an async wrapper lives in a
  consumer-side crate or a future `rizer-tracer-client-async`
  if a CLI tool surfaces the need.
- **Live integration test against a running BEAM node.** v0.1
  ships unit tests that drive a `TcpListener` in a thread
  and feed bytes from existing rizer-trace-events fixtures
  through the framing reader; full live integration with a
  `dbg:trace_port(ip, ...)` server requires spawning an
  Erlang escript and synchronising trace generation with
  the client read. Engineering reason: the wire-format
  oracle is already covered by rizer-trace-events; the
  delta this crate adds is "buffered framing from a Read
  source," and that is exercised end-to-end via the
  TcpListener test without OTP coupling.

## Definition of done for v0.1

- `TracerClient<R: Read>` struct with `new`, `next_event`,
  and `Iterator` impl.
- `connect(addr) -> Result<TracerClient<TcpStream>, TracerError>`.
- `TracerError` with `Io`, `Trace`, `UnknownFrameOp` variants.
- Re-exports of `TraceEvent`, `TraceEventKind`, and key
  trace-events types so consumers do not need to depend on
  rizer-trace-events directly.
- Layer 4 entry in `crates/xtask/src/main.rs::layer_map`.
- Unit tests:
  - `Cursor<Vec<u8>>` source: feed bytes from an existing
    rizer-trace-events fixture (under
    `crates/rizer-trace-events/tests/fixtures/`), run our
    reader, assert event count and types match the
    file-mode reader's output for the same bytes.
  - Truncated header / truncated body / unknown op cases
    return the expected error variants.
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
cap at a sanity ceiling (currently 64 MB, named in the
implementation) so a corrupted size field does not request
gigabytes. Above the cap returns
`TracerError::Trace(TraceError::TruncatedFrameBody { .. })`
or a dedicated `OversizedFrame` variant -- decide at impl
time which fits cleanest.

## Performance budget

- Workload: continuous trace stream with bursts up to
  ~10000 events/sec. The per-event work is dominated by
  ETF decoding and event-tag tuple matching, both
  inherited from rizer-trace-events.
- Budget: under 50 microseconds per event for typical
  shapes (call / return / send / recv) on the inherited
  workload. The streaming layer adds two `read_exact` calls
  and one `Vec` resize per frame; that overhead is small
  compared to ETF decoding.
- Benchmarks: not earned at v0.1. Same posture as the
  trace-events scope doc.

## Test strategy

- **Cursor-based unit tests.** Feed bytes from existing
  rizer-trace-events fixtures (no new fixture bytes need to
  be invented). Assert the streaming reader yields events
  matching what the slice-mode `events()` iterator yields
  for the same bytes.
- **Per-error-variant unit tests.** Truncated header /
  truncated body / unknown op / EOF mid-frame.
- **In-process TcpListener integration test.** Spawn a
  thread running a `TcpListener` on `127.0.0.1:0`, accept
  the connection, write fixture bytes, then wait for the
  client to read them. Assert event stream matches.
- **No oracle file.** Per ADR 0008's adapter-crate
  carve-out: the wire-format oracle is owned by
  `rizer-trace-events`; this crate's value-add is
  buffered framing from a Read source, which has no
  format-decoder bias risk to verify. Adapter-crate
  cadence is the discipline.
- **No fuzz target.** Frame format is well-bounded; the
  underlying parser already handles malformed inputs
  cleanly. Fuzzing earns its place if a real-world live
  trace surfaces an issue the existing tests miss.

## Runtime stance

I/O-allowed (Layer 4): generic over any `Read` source; the
`connect` helper does the TCP plumbing via `std::net`. No
async, no logging, no salsa. `Send + Sync` only when the
underlying `Read` is `Send + Sync` (the generic propagates
the bound). Std-only plus `rizer-trace-events`,
`rizer-symbols` (re-exports), `rizer-etf` (re-exports
through trace-events), and `thiserror`. No `unsafe`, no
panics on user input or socket bytes.

## Open questions

1. **Oversized-frame handling.** When a (corrupted or
   adversarial) header declares `Size = 4 GB`, how do we
   want to surface it? Options: a hard cap returning a
   dedicated error variant, a configurable cap on
   `TracerClient::new`, or "trust the source" (no cap). v0.1
   ships a hard cap at 64 MB with the dedicated
   `Trace(TraceError::TruncatedFrameBody{..})` shape; the
   choice can be revisited if a real-world trace produces
   legitimately large frames.
2. **Server-side fixture capture.** v0.1 does not commit a
   captured TCP-side recording (we replay file fixtures
   through the Read interface to test framing). If a future
   case needs server-side fixture capture, the xtask
   pattern would mirror `gen-trace-events-fixtures` with an
   Erlang escript that runs `dbg:trace_port(ip, ...)` and
   captures the wire bytes via a small client.
3. **Async wrapper crate.** The `tokio` / `async-std`
   question across rizer (open question 3 in plan.md) is
   not specific to this crate but will surface here when a
   long-running server consumer arrives.

## Notes on design choices

- **Generic `Read` rather than concrete `TcpStream`.** Tests
  use `Cursor<Vec<u8>>`, sandboxed deployments may use
  alternative transports (TLS via `rustls::Stream`, Unix
  sockets, file-as-stream). Concrete `connect()` covers
  the common case without forcing every consumer through
  TCP.
- **Wire-format duplication, not re-export of rizer-trace-events
  framing internals.** The `Frames` iterator in
  rizer-trace-events is `&[u8]`-based; we cannot
  point-of-fork it into a `Read`-based version without
  exposing internals. The framing is small (~30 lines)
  and the `dbg.erl:read_term` doc is the authority. ADR
  0008's oracle on rizer-trace-events covers wire shape;
  duplicating the framing here is local complexity, not
  global, and the layer rule keeps the duplication
  one-directional.
- **No re-export of `frames()` from this crate.** The
  slice-mode iterator belongs in rizer-trace-events;
  consumers that want it depend on that crate directly.
  This crate exposes only the streaming surface.
- **Direct `rizer-etf` dep despite trace-events being the
  primary upstream.** rizer-trace-events exposes
  `parse_event(Term)` (post-decode) and `frames(&[u8])`
  (pre-decode iterator over slices), but no mid-level
  "decode this body slice into an event" helper. After
  reading a frame body from the streaming source we need
  to call `rizer_etf::decode_with_prefix` then
  `parse_event`. We could lobby for a
  `decode_and_parse(bytes: &[u8]) -> Result<TraceEvent,
  TraceError>` helper in trace-events; for v0.1 the direct
  ETF dep is the cleanest cut. Layer 4 -> Layer 2 is
  permitted (ADR 0009 same-layer-DAGs amends ADR 0001 to
  allow non-cyclic descents). `EtfDecodeError` is re-
  exported so consumers do not need to add a direct
  rizer-etf dep of their own.
