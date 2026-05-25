# rizer-cprof-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `rizer-symbols`, `rizer-etf`,
`rizer-cprof`, `rizer-cprof-blocking`, `rizer-rpc`,
`rizer-rpc-tokio`, `rizer-erldist`, `rizer-erldist-tokio`)
Peer-OTP: 19.0+ (cprof BIF surface has been stable since at
least OTP 19; default range per
`docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's call-count profiling API. A tool builder
calls `CprofTokioClient::sample(scope, duration).await` to run a controlled
measurement window -- start breakpoints, sleep remotely, analyse, stop --
and get back a `CprofAnalysis` value. Alternatively, the fine-grained
controls (`start`, `analyse`, `stop`, `restart`) are available for longer
profiling passes.

The async counterpart of `rizer-cprof-blocking`. Wire encoding is shared
via `rizer-cprof-blocking::_internals`; only the drive loop differs
(`AsyncClient` from `rizer-rpc-tokio` instead of `BlockingClient`).

The component pieces:

- `rizer-cprof-blocking` provides the wire encoders and `CprofScope`.
- `rizer-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `rizer-erldist-tokio` carries the envelopes over distribution.
- `rizer-cprof` decodes the `analyse/*` reply ETF into typed `CprofAnalysis`.

This crate is the tokio client half of the `rizer-cprof` capability triplet
(ADR 0029). The sans-io codec is `rizer-cprof`; the blocking sibling is
`rizer-cprof-blocking`. All three share the same wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions.

References:

- `~/github/erlang/otp/lib/tools/src/cprof.erl`:
  `start/0` (line 72), `start/1` (line 84), `start/2` (line 107),
  `start/3` (line 122), `stop/0` (line 133), `restart/0` (line 187),
  `analyse/0` (line 310), `analyse/1` (line 333), `analyse/2` (line 373).

## In scope

- `CprofTokioClient<A: AsyncAdapter>` with `connect` + `with_adapter`
  constructors; `start`, `analyse`, `analyse_limit`, `analyse_module`,
  `stop`, `restart`, and `sample` async methods.
- Window-aware `run_rpc_with_timeout` for the `timer:sleep/1` leg.
- `CprofTokioClientError` with `From<DriveError<A::Error>>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling.

## Out of scope

- **Node-bound construction** -- deferred to `rizer-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `rizer-dist-pool-tokio`.
- **TLS transport** -- out of domain.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
plus the window duration.
