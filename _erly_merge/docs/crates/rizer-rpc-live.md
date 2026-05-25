# rizer-rpc-live

Status: ready (v0.1)
Layer: 5 (ADR 0009 same-layer DAG with `rizer-rpc-blocking` and the
`-live` client crates)

## What this crate is

The shared blocking live-RPC client base for the phase-9.5 `-live`
wrapper crates. A survey of the 19 `-live` crates found 17 carried a
byte-identical client core -- the same `{ adapter, rpc, peer_info,
rpc_timeout }` struct, the same `connect` / `with_adapter` / `peer` /
`close` / `set_rpc_timeout` lifecycle, and the same send + drive
round-trip plumbing -- differing only in their per-crate typed error.
This crate hosts that core once as [`LiveClient<A, E>`] plus the
[`LiveError`] trait each wrapper's error type implements.

It is the connection-half extraction described in ADR 0017 / the
roadmap: the duplicated control-plane plumbing lives once, while each
wrapper keeps its own typed error and its domain-specific query
methods. A wrapper becomes a thin newtype:

```rust
pub struct ProcessInfoClient<A: Adapter = DistConnection>(
    LiveClient<A, ProcessInfoClientError>,
);
```

delegating the lifecycle methods and calling `self.0.run_rpc(env)` from
each typed query method.

## Scope

### Entry points

- `pub struct LiveClient<A: Adapter, E: LiveError>` -- the shared
  client. Generic over the control-plane adapter `A` (so tests
  substitute a recording mock; production uses `DistConnection` or
  `rizer-node`'s `NodePeerHandle`, both `Adapter`s) and the wrapper's
  error type `E`.
- `LiveClient::<DistConnection, E>::connect(local, peer, cookie,
  options) -> Result<Self, E>` -- EPMD lookup + dist handshake via
  `rizer_erldist_blocking::connect`, then synthesises the `Rpc`
  caller identity. Maps a connect failure through `E::from_connect`.
- `LiveClient::with_adapter(adapter, rpc, peer_info) -> Self` -- the
  composition point for non-default adapters: a wrapper's
  recording-mock `with_adapter` and any Node-bound constructor build
  the adapter + `Rpc` themselves and hand them here.
- `LiveClient::run_rpc(env: RpcEnvelope) -> Result<Term, E>` -- drives
  one request/reply round-trip: encode the call, send through the
  adapter, block (up to the client's `rpc_timeout`) for the correlated
  reply via `rizer_rpc_blocking::drive`. Maps drive failures through
  `E::from_rpc_timeout` / `from_node_down` / `from_adapter`.
- `LiveClient::run_rpc_with_timeout(env, timeout)` -- the same, with an
  explicit per-call deadline overriding the client default (for calls
  whose round-trip time is intrinsic: a `timer:sleep` leg, a long
  `analyze`). The wrappers' profilers use this.
- `LiveClient::set_default_gleader(Option<Pid>)` -- forwards to
  `Rpc::set_default_gleader`; a config passthrough (like
  `set_rpc_timeout`) for wrappers whose calls produce IO and must route
  it to the peer-side `user` group leader (the profilers bootstrap this
  after connecting).
- `LiveClient::peer()` / `rpc_timeout()` / `set_rpc_timeout()` /
  `close()` -- the lifecycle surface every wrapper re-exposes.
- `pub const DEFAULT_RPC_TIMEOUT: Duration` (5s) -- the per-call
  deadline a freshly-built client uses until overridden.
- `pub trait LiveError` -- four constructors (`from_connect`,
  `from_adapter`, `from_rpc_timeout`, `from_node_down`) the wrapper's
  error implements. The implementation is mechanical (one constructor
  per the `Connect` / `Adapter` / `RpcTimeout` / `NodeDown` variant
  every wrapper error already carries).

### Per-instance RPC timeout

The per-call timeout lives on the client and is configurable via
`set_rpc_timeout`. This is the single home for the knob the survey
flagged would otherwise be 17 blind field-adds.

## Out of scope

### Out of domain

- **Borrow-based clients.** `rizer-cover-blocking` holds a borrowed
  connection rather than owning the adapter; it does not fit the
  owned-`LiveClient` shape and stays standalone.
- **Lifecycle-session wrappers.** `rizer-trace-blocking`'s `TraceSession`
  and `CoverSession` drive a multi-step lifecycle (start / collect /
  stop) over a held connection rather than discrete one-shot RPCs;
  the session machinery is the value-add and stays standalone. (Such
  a wrapper may still *compose* a `LiveClient` internally if useful.)
- **The sans-io codecs.** Encoding calls and parsing replies stays in
  each domain crate (`rizer-process-info`, ...); this crate only
  drives the round-trip and hands back the raw reply `Term`.
- **Async / runtime drive loops.** This is the blocking base over
  `rizer-rpc-blocking`. An async base, if ever wanted, is a sibling.

### Deferred (with engineering reason)

(None outstanding.)

## Definition of done

- `LiveClient` drives a one-shot RPC over any `Adapter`, maps every
  failure mode through `LiveError`, and exposes the lifecycle surface
  the wrappers re-expose. Done.
- Unit tests over a recording mock adapter cover the success path and
  all three drive-failure mappings (adapter error, node-down, timeout)
  plus the timeout-default and peer-exposure invariants. Done.
- The wrappers migrated to the base, proving the newtype shape end-to-end
  against a real OTP node (each wrapper's own realotp suite). Done: all 17
  uniform wrappers are thin newtypes over `LiveClient` (pilot
  `rizer-process-info-blocking`, then the profilers and the remaining
  query/lifecycle wrappers). `rizer-cover-blocking` (borrow-based) and the
  `rizer-trace-blocking` lifecycle sessions stay standalone by design.

## Performance budget

Cold-path "don't be embarrassing": the base adds one struct
indirection and no allocation on the no-error path (the round-trip
cost is dominated by the network and `rizer-rpc-blocking`'s drive
loop, which owns its own budget). No benchmark; the workload is a
single blocking round-trip per call.

## Test strategy

Mock-driven unit tests (`rizer_otp_harness::mock::MockAdapter`) for the
drive loop and error mapping. There is no wire format or protocol of
its own, so no differential oracle applies (ADR 0008 is for format /
protocol crates; the drive loop's real-OTP validation is inherited
through each migrated wrapper's `realotp` suite, which exercises
`LiveClient` end-to-end against a live node).

## Runtime stance

Blocking. Owns the `rizer-rpc-blocking` drive loop; not sans-io. No
tokio / async-std. No logging (errors are values).

## Open questions

(None outstanding.)
