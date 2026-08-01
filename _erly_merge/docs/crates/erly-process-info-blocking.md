# erly-process-info-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-process-info`, `erly-symbols`,
`erly-etf`, `erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-process-info`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for
`erlang:process_info/1,2`, `erlang:processes/0`, and the
`save_calls` form of `erlang:process_flag/3`. Pairs with
`erly-process-info` (the sans-io codec, layer 4); this crate
owns the connection-driving wrapper:

- `ProcessInfoClient<A: Adapter>` -- a connection-owning client
  generic over the `erly-erldist::Adapter` trait (re-exported via `erly-erldist-blocking`).
- `ProcessInfoClient::connect(local, peer, cookie, options)` --
  performs the EPMD lookup + dist handshake + local-caller
  synthesis, returning a ready-to-use client. The **standalone**
  constructor per ADR 0022; fabricates a `self_pid`.
- `ProcessInfoClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the caller already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_process_info_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `ProcessInfoClient`
  itself without violating the layer rule (`erly-node-blocking` is
  layer 7, this crate is layer 5);
  `Node::start_process_info_blocking` borrows a real local pid
  from the Node's `ProcessRegistry`, wires this client to the
  Node-owned adapter, and returns `(ProcessInfoClient, Pid, Mailbox)` so
  the caller can `recv` on the mailbox. See
  *Identity sources* below.
- Four typed methods (`info`, `info_items`, `list_processes`,
  `process_flag_save_calls`) each calling the sans-io sibling's
  encoder, driving the RPC round trip, and decoding via the
  sibling's decoder. `info` and `info_items` take an owned target
  pid so `list_processes().into_iter()` can feed a sweep without
  cloning each identity.
- `ProcessInfoClientError` -- the blocking error type, with eight
  variants covering both codec-side failures (re-surfaced via
  `From<ProcessInfoError>`) and blocking-only failures
  (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
  Includes `BadRpc` lifted from the codec for top-level visibility.
- **Async sibling.** Lives in `erly-process-info-tokio`, which has
  shipped and provides the async surface for long-running server
  callers that need non-blocking I/O (per ADR 0028).

Tool builders that want only the encoders / decoders without
the I/O stack compose against `erly-process-info` directly;
the cluster-toolkit `erly-cluster::process` (chunk 2 of
cluster consolidation) is the canonical sans-io caller.

Reference: `erts/preloaded/src/erlang.erl:5573-5601, 8684`
(`process_info/1` at 5573, `processes/0` at 5598, `process_info/2` at 8684).

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`ProcessInfoClient::connect`). The constructor
  above synthesises a fabricated `self_pid` against the
  supplied `LocalCaller`. The pid is never registered with any
  peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  callers with no `erly-node-blocking` use this path.

- **Node-bound** (`Node::start_process_info_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025 -- the representative
  Node-hosted `-blocking` family).
  When a caller is running a `erly_node_blocking::Node`, the
  Node-bound constructor borrows a real local pid from the
  Node's `ProcessRegistry`, binds this client to it, and
  returns `(ProcessInfoClient, Pid, Mailbox)` so the caller
  can `recv` on the mailbox. Reply routing lands in a real mailbox;
  `group_leader: self_pid` becomes meaningful (IO arrives as
  messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF coverage that
`erly-process-info` does not already provide -- it is the I/O
adapter for the codec, no more. The full BIF coverage,
behavioural guarantees, type rationale, performance budget,
and test strategy live in `docs/crates/erly-process-info.md`.

What this crate adds on top of the codec:

- The `ProcessInfoClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The four blocking methods (`info`, `info_items`,
  `list_processes`, `process_flag_save_calls`).
- The five blocking-only `ProcessInfoClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus `BadRpc`
  lifted from the codec for top-level visibility.
- `From<ProcessInfoError> for ProcessInfoClientError` so codec
  errors flatten naturally into the blocking error.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root -- including the types reachable one
step further in, as a public field or variant payload of a type the
client itself hands over -- so nobody needs a second dependency to
spell something they were given (`cargo xtask check-reexports`
enforces the first step of that; the second is reviewed).

- The `erly-process-info` typed shapes, including `LastCall` -- the
  payload of `LastCalls::Enabled`, so matching the entries out of a
  `last_calls` result this crate returns needs it.
- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName`, `Pid` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, `Item`,
  and the codec error type live in `erly-process-info`.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
- **Async surface.** Lives in the `erly-process-info-tokio` crate
  (ADR 0028), which has shipped; out of domain for this blocking crate.

### Deferred (with engineering reason)

- **Streaming `list_processes`.** Cluster-of-thousands
  workloads may want sharded enumeration via
  `erlang:processes_iterator/0`. *Engineering reason:*
  `processes_iterator/0` was introduced in OTP 28.0; the
  supported peer-OTP floor is 26+. Calling a BIF absent on the
  peer surfaces as a `badrpc` shape that varies by OTP version.
  Unblocks when the peer floor moves to 28+.

## Definition of done for v0.1

- `info`, `info_items`, `list_processes`,
  `process_flag_save_calls` work end-to-end against a real OTP
  node (realotp integration test). `process_flag_save_calls`
  covers a full round trip (default 0 -> set 5 -> restore 0,
  each call asserting the returned *previous* value) plus the
  non-local-pid `BadRpc` path.
- Mock-adapter lifecycle tests confirm: reentrant in sequence,
  no extra envelopes on drop, connection-usable after error.
- Reply-unwrapping tests cover top-level `undefined` /
  proplist / malformed paths.
- Decoder edge-case tests cover all 41 `Item` variants.
- `From<ProcessInfoError>` flattens each codec variant into
  the matching live variant.
- All five workspace gates green.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model:
cookie-authenticated handshake.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip.
Crate-local work (drive loop + codec dispatch) is microseconds.
Benchmarks deferred-with-trigger per ADR 0015.

## Test strategy

- **Mock-adapter tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter`; assert lifecycle
  invariants and reply-shape envelopes. Pure decoder edge-cases
  live next to the codec in
  `erly-process-info::tests::decoding` (re-homed post-ADR-0017).
- **Real-OTP integration** (`tests/realotp.rs`):
  end-to-end against an ephemeral `erl` node from
  `erly-otp-harness::OtpFixture`. Runs by default; self-skips
  when the toolchain is absent (`OtpFixture::start` returns
  `None`). Per ADR 0016 (adapter-crate oracle carve-out), no
  codec oracle.

## Runtime stance

`Send` (the underlying `DistConnection` is `Send`); `!Sync`
(one caller per connection -- `&mut self` on every call; share
across threads by wrapping in a `Mutex`).

## Open questions

None at v0.1.

## Cross-references

Foundation primitives this live crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `ProcessInfoClient` is generic over the trait, so either
  transport works without code change at the call site.
- **Multi-peer.** Drive multiple `ProcessInfoClient` instances
  from a `erly-dist-pool-blocking::Pool` for cluster-wide
  process-inspection workloads ("snapshot the message_queue_len
  of `gen_event_X` across every peer").
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for the fan-out pattern.
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` for observability around long-running
  inspection sessions; `lifecycle_events()` returns a
  `DistConnectionEvent` stream for reacting to disconnect /
  reconnect.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.
  Useful when a tool fans out `process_info` calls and the
  remote process is queueing replies faster than the local
  side drains them.

This crate installs no peer-side state, so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant here.
