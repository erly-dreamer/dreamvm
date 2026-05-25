# rizer-msacc-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-msacc`, `rizer-rpc`, `rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 19.0+ (per `msacc:available/0` `since` doc; default
range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's microstate-accounting API. A tool builder
calls `MsaccTokioClient::sample(duration).await` to run a controlled
measurement window and get back an [`MsaccData`] value, or
`MsaccTokioClient::stats().await` for an instantaneous read, without
hand-assembling RPC envelopes or feeding raw bytes through the static parser.

The async counterpart of `rizer-msacc-blocking`. The component pieces already
exist:

- `rizer-rpc` builds `rpc:call` envelopes targeting `msacc:available/0`,
  `msacc:start/1`, and `msacc:stats/0`.
- `rizer-erldist-tokio` carries those envelopes over distribution.
- `rizer-msacc` decodes the reply ETF term into typed [`MsaccData`].

What this crate adds is the async glue: a typed Duration-shaped window,
the choice between `sample` (windowed) and `stats` (instantaneous),
reply-shape unwrapping, and an `AsyncClient`-owning connection type.

The `sample` method uses `run_rpc_with_timeout` with an extended deadline
(`DEFAULT_RPC_TIMEOUT + duration`) to account for the remote BIF blocking
for the window duration.

References:

- `lib/runtime_tools/src/msacc.erl`:
  - `available/0` (line 148): availability probe.
  - `start/1` (line 190): windowed sample (blocks for `Tmo` ms).
  - `stats/0` (line 307): instantaneous read.

## In scope

- `MsaccTokioClient<A: AsyncAdapter>` with `connect` + `with_adapter`
  constructors; `available`, `sample`, and `stats` async methods.
- Window-aware `run_rpc_with_timeout` for the `msacc:start/1` leg.
- `MsaccTokioClientError` with `From<DriveError<A::Error>>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling's
  `reply_unwrapping.rs` test file.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
plus the window duration.
