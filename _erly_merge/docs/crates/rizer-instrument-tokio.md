# rizer-instrument-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-instrument`, `rizer-instrument-blocking`, `rizer-rpc`,
`rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 21.0+ (instrument BIF surface stabilised in OTP 21;
default range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's allocator instrumentation API. A tool
builder calls `InstrumentTokioClient::allocations(opts).await` or
`InstrumentTokioClient::carriers(opts).await` to snapshot the BEAM
allocator state and get back typed `Allocations` or `Carriers` values,
without hand-assembling RPC envelopes or feeding raw bytes through the
static parser.

The async counterpart of `rizer-instrument-blocking`. Wire encoding is
shared via `rizer-instrument-blocking::_internals`; only the drive loop
differs (`AsyncClient` from `rizer-rpc-tokio` instead of `BlockingClient`).

The component pieces:

- `rizer-instrument-blocking` provides the wire encoders and option types.
- `rizer-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `rizer-erldist-tokio` carries the envelopes over distribution.
- `rizer-instrument` decodes the reply ETF into typed `Allocations` / `Carriers`.

References:

- `~/github/erlang/otp/lib/runtime_tools/src/instrument.erl`:
  `allocations/1` (line 89), `carriers/1` (line 285).

## In scope

- `InstrumentTokioClient<A: AsyncAdapter>` with `connect` + `with_adapter`
  constructors; `allocations` and `carriers` async methods.
- `InstrumentTokioClientError` with `From<DriveError<A::Error>>`.
- `{error, not_enabled}` detected and surfaced as `NotEnabled` (not `Decode`).
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
