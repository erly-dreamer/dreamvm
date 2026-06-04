# erly-fprof-tokio

Status: anticipated (Wave 4 of the concurrency buildout)
Layer: 5 (depends on `erly-symbols`, `erly-etf`,
`erly-fprof`, `erly-fprof-blocking`, `erly-rpc`,
`erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 19.0+ (fprof BIF surface has been stable since at least
OTP 19; default range per `docs/stewardship/peer-otp-range.md`)

## What this crate is

The async tokio client for OTP's fprof trace lifecycle. A tool builder
calls `FprofTokioClient::sample(filename, procs, duration).await` to run
a controlled trace window -- start tracing, sleep remotely, stop tracing,
profile the trace file -- in one async call; or uses the fine-grained
`trace_start` / `trace_stop` / `profile_file` controls for multi-step
profiling passes.

The async counterpart of `erly-fprof-blocking`. Wire encoding is shared
via `erly-fprof-blocking::_internals`; only the drive loop differs
(`AsyncClient` from `erly-rpc-tokio` instead of `BlockingClient`).

## Gleader bootstrap

`FprofTokioClient::connect` bootstraps the default group leader before
spawning the `AsyncClient` driver task: `erlang:whereis(user)` is issued
directly against the raw async adapter using the `Rpc` state machine's
`call` / `on_event` / `poll` methods, and the returned pid is installed
via `Rpc::set_default_gleader`. Once the gleader is set, `AsyncClient`
is spawned with the pre-configured `Rpc`.

This is mandatory: fprof's `profile/N` and `analyse/N` capture
`group_leader()` at request-build time and store it on the `#profile{}`
record. Without a real group leader, the remote IO calls block forever
on a dead synthesised pid. See `erly-fprof-blocking::FprofClient::connect`
for the full OTP-source rationale.

The component pieces:

- `erly-fprof-blocking` provides the wire encoders and `FprofProcs`.
- `erly-rpc-tokio` drives the RPC correlation via `AsyncClient<A, E>`.
- `erly-erldist-tokio` carries the envelopes over distribution.
- `erly-fprof` decodes locally-retrieved trace files (retrieval is
  out-of-domain; see blocking sibling's scope doc).

References:

- `~/github/erlang/otp/lib/tools/src/fprof.erl`:
  `trace/1` (line 882), `profile/0` (line 958), `profile/1` (line 1056).
- `~/github/erlang/otp/lib/kernel/src/rpc.erl:173-200`
  (rex worker `set_group_leader`), `fprof.erl:1259`, `fprof.erl:3148`.

## In scope

- `FprofTokioClient<A: AsyncAdapter>` with `connect` + `with_adapter`
  constructors; `trace_start`, `trace_stop`, `profile`, `profile_file`,
  and `sample` async methods.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every async method).
- Connect-time gleader bootstrap via async single-RPC drive before
  `AsyncClient::spawn`.
- Window-aware `run_rpc_with_timeout` for the `timer:sleep/1` leg.
- `FprofTokioClientError` with `From<DriveError<A::Error>>`.
- `MockAsyncAdapter`-backed unit tests mirroring the blocking sibling.

## Out of scope

- **Node-bound construction** -- deferred to `erly-node-tokio` (Wave 6).
- **Differential oracle** -- not applicable; this is a view crate per ADR 0016.
- **Connection pooling** -- out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport** -- out of domain.
- **Trace file transfer** -- out of domain; retrieval is the operator's concern.

## Performance budget

Cold-path "don't be embarrassing". Bottleneck is the network round trip
plus the trace window duration.
