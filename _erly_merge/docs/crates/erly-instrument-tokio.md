# erly-instrument-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-instrument`, `erly-instrument-blocking`, `erly-rpc`,
`erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 27.0+ (inherits `erly-instrument`; the BIFs exist
earlier, but the typed bucket semantics documented by the base
crate are OTP 27+)

## What this crate is

The async tokio client for OTP's allocator instrumentation API. A tool
builder calls `InstrumentTokioClient::allocations(opts).await` or
`InstrumentTokioClient::carriers(opts).await` to snapshot the BEAM
allocator state and get back typed `Allocations` or `Carriers` values,
without hand-assembling RPC envelopes or feeding raw bytes through the
static parser.

The async counterpart of `erly-instrument-blocking`. Wire encoding is
shared via `erly-instrument-blocking::_internals`; only the drive loop
differs (`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).

The component pieces:

- `erly-instrument-blocking` provides the wire encoders and option types.
- `erly-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-instrument` decodes the reply ETF into typed `Allocations` / `Carriers`.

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

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip.
