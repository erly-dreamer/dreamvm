# rizer-rpc-blocking

Status: ready
Release: v0.1
Layer: 5 (see xtask layer map; depends on `rizer-rpc`,
`rizer-erldist`, `rizer-erldist-blocking`, `rizer-symbols`, `rizer-etf`)

## What this crate is

The blocking glue that drives a sans-io `rizer-rpc` `Rpc` to completion
over a blocking `rizer-erldist` `Adapter`, plus the shared
`BlockingClient<A, E>` base and `BlockingError` trait used by the
phase-9.5 `-blocking` wrapper crates.

`drive` is the `rizer-rpc` analogue of the `rizer-erldist` ->
`rizer-erldist-blocking` split: a sans-io state machine on one layer,
and the synchronous loop that pumps it on the next. `rizer-rpc` does no
I/O. To complete one call, a blocking client repeats a fixed loop: poll
the adapter for inbound events (bounded by the remaining budget and an
internal slice), feed them to the `Rpc`, drain and send whatever the
`Rpc` queued in reply, then check the pending slot -- until the call
resolves, the peer drops, or the budget runs out. That loop had been
copied verbatim into well over a dozen `-blocking` client crates; this
crate holds the loop once.

A survey of the 19 `-blocking` wrapper crates found 17 carried a
byte-identical client core -- the same `{ adapter, rpc, peer_info,
rpc_timeout }` struct, the same `connect` / `with_adapter` / `peer` /
`close` / `set_rpc_timeout` lifecycle, and the same send + drive
round-trip plumbing -- differing only in their per-crate typed error.
`BlockingClient<A, E>` hosts that core once; `BlockingError` is the
trait each wrapper's error type implements. A wrapper becomes a thin
newtype:

```rust
pub struct ProcessInfoClient<A: Adapter = DistConnection>(
    BlockingClient<A, ProcessInfoClientError>,
);
```

delegating the lifecycle methods and calling `self.0.run_rpc(env)` from
each typed query method.

`BlockingClient` was formerly `LiveClient` in a separate `rizer-rpc-live`
crate, absorbed into this crate per ADR 0032.

## Scope

### drive() -- the blocking RPC drive loop

```text
pub fn drive<A: rizer_erldist::Adapter>(
    adapter: &mut A,
    rpc: &mut rizer_rpc::Rpc,
    pending_id: rizer_rpc::PendingId,
    timeout: Duration,
) -> Result<rizer_etf::Term, DriveError<A::Error>>;

pub enum DriveError<E: std::error::Error + 'static> {
    Timeout,        // per-call budget elapsed before a reply
    NodeDown,       // pending slot became Status::Unknown (e.g. after Closed)
    Adapter(E),     // adapter send/poll error, typed error preserved (#[source])
}
```

The caller enqueues the call on the `Rpc` (`Rpc::call` etc.), sends the
returned initial envelope, then hands the `pending_id` to `drive`.
`drive` only drains *subsequent* outbound the `Rpc` queues in reaction
to inbound events (alias cleanup, `MONITOR_P_EXIT`, ...). Consumers wrap
`drive` to attach a call label and map `DriveError` into their own error
type, so each crate keeps its error identity while the loop lives here.
The generic `DriveError<A::Error>` carries the typed adapter error as a
chained `source` rather than stringifying it, so a consumer can box it,
downcast it, or re-wrap it without losing the type.

### BlockingClient<A, E> + BlockingError -- the shared client base

```text
pub struct BlockingClient<A: Adapter, E: BlockingError> { ... }

impl<E: BlockingError> BlockingClient<DistConnection, E> {
    pub fn connect(local, peer, cookie, options) -> Result<Self, E>;
}

impl<A: Adapter, E: BlockingError> BlockingClient<A, E> {
    pub fn with_adapter(adapter, rpc, peer_info) -> Self;
    pub fn peer(&self) -> &PeerInfo;
    pub fn rpc_timeout(&self) -> Duration;
    pub fn set_rpc_timeout(&mut self, Duration);
    pub fn set_default_gleader(&mut self, Option<Pid>);
    pub fn close(self);
    pub fn run_rpc(&mut self, RpcEnvelope) -> Result<Term, E>;
    pub fn run_rpc_with_timeout(&mut self, RpcEnvelope, Duration) -> Result<Term, E>;
}

pub const DEFAULT_RPC_TIMEOUT: Duration; // 5s

pub trait BlockingError: Sized {
    fn from_connect(err: DistBlockingError) -> Self;
    fn from_adapter(err: Box<dyn Error + Send + Sync>) -> Self;
    fn from_rpc_timeout(call: &'static str) -> Self;
    fn from_node_down(call: &'static str) -> Self;
    fn from_zero_creation(source: ZeroCreation) -> Self;
}
```

The `run_rpc` / `run_rpc_with_timeout` methods encode the call, send
through the adapter, and block (up to the configured deadline) for the
correlated reply via `drive`. Drive failures are mapped through the
`BlockingError` constructors so each wrapper keeps its own typed error
identity while the transport plumbing lives here.

The per-call timeout lives on the client and is configurable via
`set_rpc_timeout`; `run_rpc_with_timeout` accepts a per-call override for
calls whose round-trip time is intrinsic (a `timer:sleep` leg, a long
`analyze`). The profilers use this.

`set_default_gleader` forwards to `Rpc::set_default_gleader`; wrappers
whose calls produce IO (the profilers) bootstrap the peer-side `user` pid
here after connecting so profiler output is routed correctly.

## Out of scope

### Out of domain

- **Encoding and decoding.** `rizer-rpc` owns envelope construction and
  reply interpretation. `drive` threads an already-decoded reply `Term`
  back to the caller; it does not inspect it.
- **Multiplexed / concurrent driving.** `drive` drives one `pending_id`
  to completion. Driving several in-flight calls concurrently, or
  interleaving message processing with RPC completion, is the consumer's
  job (they own the `Rpc` and adapter between calls). This crate is the
  one-call-to-completion primitive, not a scheduler.
- **The orphan-aware install drive.** `rizer-anchor`'s
  `drive_install_pending` has load-bearing differences -- it inspects the
  event batch for `DistEvent::Closed`, treats adapter errors as
  "connection dropped" rather than propagating them, distinguishes
  timeout from disconnect via an `OrphanState`, and returns a decoded
  `Pid` -- so it stays local to `rizer-anchor`. It is a different
  algorithm, not a copy of this loop.
- **Borrow-based clients.** `rizer-cover-blocking` holds a borrowed
  connection rather than owning the adapter; it does not fit the
  owned-`BlockingClient` shape and stays standalone.
- **Lifecycle-session wrappers.** `rizer-trace-blocking`'s `TraceSession`
  drives a multi-step lifecycle (start / collect / stop) over a held
  connection rather than discrete one-shot RPCs; the session machinery is
  the value-add and stays standalone.
- **The sans-io codecs.** Encoding calls and parsing replies stays in each
  domain crate (`rizer-process-info`, ...); this crate only drives the
  round-trip and hands back the raw reply `Term`.
- **Async.** Sans-io / std-only. An async equivalent, if ever wanted,
  is a sibling, not a feature of this crate (mirrors the
  `rizer-erldist-blocking` / future async-adapter split). The future
  `rizer-rpc-tokio` will host `AsyncBlockingClient` and `AsyncBlockingError`
  as the async capability triplet peer per ADR 0029.

### Deferred (with engineering reason)

None. The crate covers its declared domain (drive one pending RPC to
completion over a blocking adapter; host the shared `BlockingClient` base
and `BlockingError` trait) completely. A multi-pending or "drive until any
of N resolve" variant is not deferred work waiting on engineering -- it is
out-of-domain above.

## Definition of done for v0.1

- [x] `drive` implements the canonical poll / on_event / drain-send /
  poll-status loop with a bounded per-call timeout.
- [x] `DriveError` preserves the typed adapter error (no stringify).
- [x] `BlockingClient<A, E>` hosts the shared client struct, lifecycle,
  and `run_rpc` / `run_rpc_with_timeout` plumbing.
- [x] `BlockingError` trait with five constructors; 17 `-blocking` wrapper
  crates implement it.
- [x] Unit tests cover all four exit paths (reply, timeout, node-down,
  adapter error) over `MockAdapter` plus a local poll-failing adapter;
  unit tests for `BlockingClient` cover the success path, all three
  drive-failure mappings, timeout default, peer exposure, gleader passthrough,
  and post-node-down consistency.
- [x] Scope doc (this file) with Out-of-scope classified.
- [x] Registered in the xtask layer map (layer 5).
- [x] `just gate` green (fmt, clippy `-D warnings`, check-layers).

## Trust model

Inherits. `drive` trusts the `Rpc` and `Adapter` it is handed: the
`Rpc` is a validated state machine (protocol tier), the `Adapter`
surfaces decode errors as typed `Err` values, and reply decoding is
`rizer-rpc`'s responsibility. `drive` itself makes no trust decisions
about wire bytes -- it never sees them. `BlockingClient` inherits the
same trust model.

## Performance budget

A function extraction with zero overhead over the 23 hand-copied loops
it replaces: the same poll/drain/send sequence, the same 200 ms maximum
poll slice, no added allocation. Workload: one RPC round trip. Budget:
bounded by `timeout`; in the common case the loop runs two iterations
(send, then receive the reply). No benchmark: there is nothing to
measure that the inlined copies did not already do identically.
`BlockingClient` adds one struct indirection and no allocation on the
no-error path.

## Test strategy

Unit tests over `rizer_otp_harness::mock::MockAdapter` drive a
`mock_rpc()` exactly as the `-blocking` clients do (enqueue, send initial
envelope, `drive`), pinning each exit path. The adapter-poll-error path
uses a local poll-failing adapter -- the documented exception for a
failure shape the shared harness mock does not model. `BlockingClient`
tests (in `tests/unit.rs`) cover the lifecycle surface and all
`BlockingError` mappings.

No ADR-0008 differential oracle, and not via a carve-out: ADR 0008
governs format and protocol crates, and this crate is neither. It
encodes nothing and decodes nothing -- it orchestrates `rizer-rpc`'s
envelopes (pinned by `rizer-rpc`'s own oracle) and threads
already-decoded reply `Term`s through. There is no wire surface of its
own to pin, so ADR 0008 does not apply. Every `-blocking` crate's
real-OTP suite drives real RPCs through this base, so its behaviour
against a live node is exercised end-to-end.

## Runtime stance

Blocking (not sans-io for `BlockingClient`; sans-io orchestration for
`drive`). The blocking happens inside the consumer-supplied
`Adapter::poll` / `Adapter::send`. Std-only, no tokio / async-std.

## Open questions

- **Could `rizer-anchor`'s orphan-aware install drive share a lower-level
  primitive with `drive`?** Both poll/drain/send/check-status, but the
  orphan variant's control flow (Closed-in-batch detection, error
  swallowing, `OrphanState`, `Pid` return) differs enough that factoring
  a shared inner step would obscure both. Revisit only if a third
  orphan-aware consumer appears.
