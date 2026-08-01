# erly-system-info-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-system-info`, `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-system-info`)

## What this crate is

The blocking client of the `erly-system-info` capability per
ADR 0029 (which broadened ADR 0017's sans-io / -blocking split:
every capability ships as a sans-io codec, a `-blocking` client,
and a `-tokio` client). Pairs with `erly-system-info` (the
sans-io codec, layer 4); this crate owns the connection-driving
wrapper. The tokio sibling `erly-system-info-tokio` shipped in
Wave 4 and shares the same wire shape and method names.

See `docs/stewardship/capability-family-shape.md` for the
cross-crate shape conventions (entry points, BadRpc lifting,
group-leader handling, test strategy).

- `SystemInfoClient<A: Adapter>` -- a connection-owning client
  generic over the `erly-erldist::Adapter` trait (re-exported via `erly-erldist-blocking`).
- `SystemInfoClient::connect(local, peer, cookie, options)` --
  the **standalone** constructor per ADR 0022; fabricates a
  `self_pid`.
- `SystemInfoClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the caller already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_system_info_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `SystemInfoClient`
  itself without violating the layer rule (`erly-node-blocking` is
  layer 7, this crate is layer 5);
  `Node::start_system_info_blocking` borrows a real local pid from
  the Node's `ProcessRegistry`, wires this client to the
  Node-owned adapter, and returns `(SystemInfoClient, Pid)` so
  the caller can `recv` on the mailbox. See *Identity
  sources* below.
- Typed methods: `system_info`, `system_info_many`,
  `statistics`, `memory`, `memory_one`, `nodes`,
  `nodes_filtered`, `nodes_with_info`, `nodes_with_info_iter`,
  `system_flag`, `schedulers_online`.
- Re-exported mutation types include `MaxHeapSize`,
  `MaxHeapSizeOptions`, `MaxHeapSizeSettings`, `SystemFlag`,
  `SystemFlagPrevious`, and `TimeOffset`.
- `SystemInfoClientError` -- ten variants (five codec-side
  re-surfaced via `From<SystemInfoError>`: `BadRpc`,
  `UnexpectedReply`, `DecodeKey`, `FlagValueOverflow`,
  `NestedMultiFilter`; five blocking-only: `Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`).

Tool builders that want only the encoders / decoders without
the I/O stack compose against `erly-system-info` directly.

Reference: `~/github/erlang/otp/erts/preloaded/src/erlang.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`SystemInfoClient::connect`). The constructor
  above synthesises a fabricated `self_pid` against the
  supplied `LocalCaller`. The pid is never registered with any
  peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  callers with no `erly-node-blocking` use this path. This is the
  only constructor shipping today.

- **Node-bound** (`Node::start_system_info_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025). When a caller is
  running a `erly_node_blocking::Node`, the Node-bound constructor
  borrows a real local pid from the Node's `ProcessRegistry`,
  binds this client to it, and returns the pid to the caller
  so they can `recv` on the mailbox. Reply routing lands in a
  real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF coverage that
`erly-system-info` does not already provide -- it is the I/O
adapter for the codec. Full BIF coverage, behavioural
guarantees, type rationale, performance budget, and test
strategy live in `docs/crates/erly-system-info.md`.

What this crate adds on top of the codec:

- The `SystemInfoClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The eleven blocking methods (`system_info`, `system_info_many`,
  `statistics`, `memory`, `memory_one`, `nodes`,
  `nodes_filtered`, `nodes_with_info`, `nodes_with_info_iter`,
  `system_flag`, `schedulers_online`).
- `pub struct NodesWithInfoIter` -- the return type of
  `nodes_with_info_iter`. Pre-fetches all node-info data in one
  RPC, then yields `Result<NodeInfo, SystemInfoClientError>` items
  from an in-memory `Vec`. Callers that need explicit type
  annotation (e.g. storing the iterator in a struct field) use
  this name.
- The five blocking-only `SystemInfoClientError` variants.
- `From<SystemInfoError> for SystemInfoClientError`.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root -- including the types reachable one
step further in, as a public field or variant payload of a type the
client itself hands over -- so nobody needs a second dependency to
spell something they were given (`cargo xtask check-reexports`
enforces the first step of that; the second is reviewed).

- The `erly-system-info` codec surface, including the four types that
  are reachable only one step in: `CpuTopologyVariant` (the payload of
  `SystemInfoKey::CpuTopologyVariant`, so `system_info` cannot be
  called with that key without it), and `DynamicTrace`,
  `MultiSchedulingStatus`, `SystemLogger` (payloads of
  `SystemInfoValue` variants and fields of the `SystemInfo` struct
  `system_info_many` returns).
- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName` (from `erly-symbols`) -- the identity type this crate's
  public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, typed
  key enums, and the codec error type live in
  `erly-system-info`.
- **Wire-format hardening / DoS resistance.** Trust model:
  cookie-authenticated peer.
- **Tokio runtime -- handled by the sibling crate
  `erly-system-info-tokio` per ADR 0028. This crate is
  blocking-only.**

## Definition of done for v0.1

- All eleven blocking methods work end-to-end against a real OTP node.
- Mock-adapter lifecycle tests confirm the standard invariants
  (reentrant in sequence, no extra envelopes on drop,
  connection-usable after error).
- Reply-unwrapping tests cover top-level shapes and malformed
  paths for each BIF.
- Real-OTP tests round-trip heap sizing, trace control, and
  time-offset finalization on a disposable node.
- Decoder edge-case tests cover each `SystemInfoKey` /
  `StatisticsKey` / `MemoryType` / `NodeFilter` variant.
- `From<SystemInfoError>` flattens each codec variant into
  the matching blocking variant.
- All five workspace gates green.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip.
Crate-local work is microseconds. Benchmarks deferred-with-
trigger per ADR 0015.

## Test strategy

- **Mock-adapter tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter`; assert lifecycle
  invariants and reply-shape envelopes, including aggregation of
  ETS settings, SNIF entries, and the sequential tracer. Pure decoder edge-cases
  live next to the codec in
  `erly-system-info::tests::decoding` (re-homed post-ADR-0017).
- **Real-OTP integration** (`tests/realotp.rs`):
  end-to-end against an ephemeral `erl` node from
  `erly-otp-harness::OtpFixture`, including all four extended
  runtime keys. Per ADR 0016 (adapter-crate
  oracle carve-out), no codec oracle; the wire-format oracle
  lives in `erly-system-info` and `erly-etf`.

## Runtime stance

`Send` but `!Sync` (the underlying `DistConnection` is `Send` but not `Sync`; see
`erly-erldist-blocking::DistConnection` doc comment). Single-threaded use is the
norm; callers needing multi-threaded access must serialise externally.

## Open questions

1. **Connection re-use across blocking client families.** Same as the
   rest of the live-node blocking family.

## Cross-references

Foundation primitives this blocking crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `SystemInfoClient` is generic over the trait, so either
  transport works without code change at the call site.
- **Multi-peer.** Drive multiple `SystemInfoClient` instances
  from a `erly-dist-pool-blocking::Pool` for cluster-wide system-info
  scans ("how many schedulers does each cluster member have?").
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for the "ask every peer
  at once" pattern.
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` for observability around long-running
  monitoring; `lifecycle_events()` returns a
  `DistConnectionEvent` stream for reacting to disconnect /
  reconnect.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.

This crate installs no peer-side state, so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant here.
