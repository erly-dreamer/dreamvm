# rizer-trace-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-trace-events`, `rizer-tracer-client`, `rizer-trace-blocking`,
`rizer-rpc`, `rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 20.0+ (dbg port-based tracer API stabilised in OTP 20;
default range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for the OTP `dbg` tracer. A tool builder calls
`TraceTokioClient::trace(&recipe).await` to start a trace session, then
drives it by calling `session.next_event().await` in a loop.

The async counterpart of `rizer-trace-blocking`. Control-plane RPCs
(setup and teardown) use `AsyncClient` from `rizer-rpc-tokio`. The
tracer data stream is a blocking `std::net::TcpStream` driven inside
`tokio::task::spawn_blocking`; `rizer-tracer-client` is built on
`std::io::Read` and does not require an async `Read` adapter for v0.1.

The component pieces:

- `rizer-trace-blocking` provides the recipe encoders, `Recipe`, `Limits`,
  `Pattern`, `ProcessSelector`, and `ProcessFlags` types.
- `rizer-rpc-tokio` drives the control-plane RPC correlation.
- `rizer-erldist-tokio` carries the envelopes over distribution.
- `rizer-tracer-client` decodes the binary frame stream from the remote
  `dbg` trace port.
- `rizer-trace-events` provides the typed `TraceEvent` output.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/dbg.erl`:
  `trace_port/2` (line ~320), `tracer/2` (line ~241),
  `tp/4`, `tpl/4` (lines ~534, ~631), `p/2` (line ~1647),
  `stop_clear/0` (line ~1750).

## In scope

- `TraceTokioClient<A: AsyncAdapter>` with `connect` + `with_adapter`
  constructors; `trace` async method returning `TraceTokioSession`.
- `TraceTokioSession` with `next_event().await` (spawn_blocking-driven
  TCP stream) and `stop().await` (issues `dbg:stop_clear()` RPC).
- `recv` match-spec bootstrap (idempotent per `TraceTokioClient`, not
  per session) when `ProcessFlags::recv` is set.
- `TraceTokioClientError` with `From<DriveError<A::Error>>`.
- `MockAsyncAdapter`-backed unit tests for control-plane reply shapes.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain.
- **Async `Read` adapter for the tracer stream** -- deferred; `spawn_blocking`
  is sufficient for v0.1 and avoids adding a new async I/O dependency.
  Revisit when a consumer's workload exposes a latency gap.
- **`max_events` / `max_duration` enforcement client-side** -- the blocking
  sibling enforces these via `LimitTracker`; porting that to async requires
  tracking start time and tying it to the `spawn_blocking` future. Deferred
  to a follow-up once a consumer anchors the API shape.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
for setup and the tracer TCP stream bandwidth.
