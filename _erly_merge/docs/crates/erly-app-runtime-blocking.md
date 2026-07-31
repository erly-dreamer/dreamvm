# erly-app-runtime-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-app-runtime`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-app-runtime`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the
OTP application BIF family. Pairs with `erly-app-runtime` (the
sans-io codec, layer 4); this crate owns the
connection-driving wrapper:

- `AppRuntimeClient<A: Adapter>` -- a connection-owning client
  generic over the `erly-erldist::Adapter` trait (re-exported via `erly-erldist-blocking`).
- `AppRuntimeClient::connect(local, peer, cookie, options)` --
  performs the EPMD lookup + dist handshake + local-caller
  synthesis, returning a ready-to-use client. The **standalone**
  constructor per ADR 0022; fabricates a `self_pid`.
- `AppRuntimeClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the caller already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_app_runtime_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `AppRuntimeClient`
  itself without violating the layer rule (`erly-node-blocking` is
  layer 7, this crate is layer 5); `Node::start_app_runtime_blocking`
  borrows a real local pid from the Node's `ProcessRegistry`,
  wires this client to the Node-owned adapter, and returns
  `(AppRuntimeClient, Pid)` so the caller can `recv` on the
  mailbox. See *Identity sources* below.
- Seven query methods covering the six-BIF query family plus the
  timeout-aware arity-1 form (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`),
  plus seventeen lifecycle-mutation methods (`load`, `unload`,
  `start`, `start_with_type`, `stop`, `ensure_started`,
  `ensure_started_with_type`, `ensure_all_started`,
  `ensure_all_started_with_type`, `ensure_all_started_with_mode`,
  `permit`, `set_env`, `set_env_with_opts`, `set_env_kv`,
  `set_env_kv_with_opts`, `unset_env`, `unset_env_with_opts`) --
  twenty-four methods total. Each encodes its arguments via the
  sans-io sibling's encoder, drives the RPC round trip, and
  decodes the reply via the sibling's decoder.
- `AppRuntimeClientError` -- the blocking error type, with ten
  variants covering both codec-side failures (re-surfaced via
  `From<AppRuntimeError>`: `BadRpc`, `UnexpectedReply`,
  `DecodeKey`, `MutationFailed`, `EnsureAllStartedFailed`) and
  blocking-only failures (`Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`). These come from the
  `erly-rpc-blocking::BlockingError` trait surface shared with
  the other live-node `-blocking` wrappers.

This crate is the blocking client half of the `erly-app-runtime`
capability triplet (ADR 0029). The sans-io codec is `erly-app-runtime`;
the tokio sibling client is `erly-app-runtime-tokio`. All three share
the same wire shape and method names.

Per ADR 0017, the sans-io codec is `erly-app-runtime`. Tool
builders that want only the encoders / decoders without the I/O
stack compose against that crate directly. The cluster-toolkit
`erly-cluster::app` is the canonical sans-io caller.

Reference: `lib/kernel/src/application.erl`.

See `docs/stewardship/capability-family-shape.md` for the
cross-crate shape conventions (entry points, BadRpc lifting,
group-leader handling, test strategy).

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`AppRuntimeClient::connect`). The constructor
  above synthesises a fabricated `self_pid` against the
  supplied `LocalCaller`. The pid is never registered with any
  peer, serves only as the originator-slot value the wire
  format demands, and inherits the `block_call` Gleader
  divergence (see `docs/by-design.md`). Mode-A initiator-only
  callers with no `erly-node-blocking` use this path. This is the
  only constructor shipping today.

- **Node-bound** (`Node::start_app_runtime_blocking`, **shipped**;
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
BIF methods and the error type are identical on either path.
State-machine logic does not branch on which constructor was
used.

## Scope

This crate's BIF coverage mirrors `erly-app-runtime` exactly --
it is the I/O adapter for the codec, no more. The full BIF
coverage, behavioural guarantees, type rationale, performance
budget, test strategy, and design notes live in
`docs/crates/erly-app-runtime.md`. The shared content is
deliberately not duplicated here: the codec doc is the
authority.

What this crate adds on top of the codec:

- The `AppRuntimeClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `pub fn rpc_timeout(&self) ->
  Duration` and `pub fn set_rpc_timeout(&mut self, timeout:
  Duration)` (default 5 s; applies to every blocking method).
- The seven blocking query methods that drive each query BIF round
  trip through an `Adapter` (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`).
- The seventeen blocking mutation methods (`load`, `unload`,
  `start`, `start_with_type`, `stop`, `ensure_started`,
  `ensure_started_with_type`, `ensure_all_started`,
  `ensure_all_started_with_type`, `ensure_all_started_with_mode`,
  `permit`, `set_env`, `set_env_with_opts`, `set_env_kv`,
  `set_env_kv_with_opts`, `unset_env`, `unset_env_with_opts`).
- The five blocking-only `AppRuntimeClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
- `From<AppRuntimeError> for AppRuntimeClientError` so codec
  errors flatten naturally into the blocking error during `?`
  propagation, including the two mutation-only variants
  (`MutationFailed`, `EnsureAllStartedFailed`).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Deferred (mirrors the codec)

BIF coverage mirrors `erly-app-runtime`; the codec doc is the
authority for the full list, including the deferred `load/2`
(distributed-nodes form), `load/1`'s raw `AppSpec` tuple form, and
`takeover/2`. See `docs/crates/erly-app-runtime.md` *Deferred*.

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, typed
  key enums, and the codec error type all live in
  `erly-app-runtime`. Adding any of those here would
  re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Tokio runtime.** Per ADR 0017 / ADR 0029 capability triplet
  shape, the async surface lives in the sibling crate
  `erly-app-runtime-tokio` (shipped). This crate is
  blocking-only by design; the two siblings are separate crates
  with separate runtime dependencies, not feature flags on one
  crate.

## Definition of done for v0.1

- The seven query methods (`which_applications`,
  `which_applications_with_timeout`, `loaded_applications`,
  `get_all_env`, `get_all_key`, `get_application`, `get_key`)
  work end-to-end against a real OTP node (realotp integration
  test).
- The seventeen mutation methods flow reply envelopes through the
  drive loop correctly (mock-adapter coverage in
  `tests/reply_unwrapping.rs`); ok-branch and error-branch
  (`MutationFailed`, `EnsureAllStartedFailed`) both exercised.
- Mock-adapter lifecycle tests confirm: reentrant in sequence,
  no extra envelopes on drop, connection remains usable after
  a decoder error.
- Reply-unwrapping tests cover `undefined` / `{ok, _}` /
  malformed paths for each query BIF and ok / error paths for
  each mutation BIF.
- `From<AppRuntimeError>` flattens each codec variant (including
  `MutationFailed` and `EnsureAllStartedFailed`) into the matching
  blocking variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference
  in `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer
has presented a valid cookie at handshake time. Same posture
as the rest of the live-node blocking family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io
sibling) + decode (sans-io sibling) + drive loop (this crate)
-- is microseconds. Benchmarks not earned (deferred-with-
trigger per ADR 0015: trigger is a workload that issues
thousands of application-runtime queries per second).

## Test strategy

- **Mock-adapter unit / lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each blocking method through
  `erly_otp_harness::mock::MockAdapter` with canned replies;
  assert lifecycle invariants and reply-shape envelopes. Pure
  decoder edge-cases live next to the codec in
  `erly-app-runtime::tests::decoding` (re-homed post-ADR-0017);
  this crate covers the blocking-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`): runs the
  BIF methods end-to-end against an ephemeral `erl` node from
  `erly-otp-harness::OtpFixture`. Self-skips when `epmd`/`erl`
  are absent. Per ADR 0016 (adapter-crate oracle carve-out), no
  separate oracle file; the codec sibling's oracle pins the wire
  shape.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<AppRuntimeClient>>` --
but moving an `AppRuntimeClient` to another thread is safe. Matches
the rest of the live-node blocking family.

## Open questions

1. **Connection re-use across multiple client families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one client per family.
   `with_adapter` already lets a caller share one authenticated
   adapter across multiple clients; a higher-level shared-
   connection convenience is speculative ergonomics with no
   domain-completeness basis. Not earned at v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest
  of the live-node blocking family. v0.1 keeps the connection-
  owning shape for symmetry; a borrowed-connection abstraction
  is speculative ergonomics. `erly-cluster::Session<'a, A>`
  already provides the borrowed-adapter shape for callers who
  need it; the two shapes are first-class and coexist.
- **Error wrapping over flattening.** `AppRuntimeClientError`
  has its own `BadRpc`, `UnexpectedReply`, and `DecodeKey`
  variants (preserving the codec's diagnostic types
  `TermDescription` and `ErrorKey`) rather than carrying a
  `Codec(AppRuntimeError)` wrapper. `From<AppRuntimeError>`
  flattens at the boundary: `BadRpc`, `UnexpectedReply`, and
  `DecodeKey` each map 1:1 from the codec, preserving the
  signal distinction between a transient remote failure
  (`BadRpc`) and a genuine protocol violation
  (`UnexpectedReply`). Call sites use `?` naturally without
  explicit conversion. `Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, and `ZeroCreation` come from the
  `erly-rpc-blocking::BlockingError` trait surface shared with the
  other live-node `-blocking` wrappers.

## Cross-references

Foundation primitives this blocking crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `AppRuntimeClient` is generic over the trait, so either
  transport works without code change at the call site.
- **Multi-peer.** Drive multiple `AppRuntimeClient` instances
  from a `erly-dist-pool-blocking::Pool` for cluster-wide application
  / runtime queries. Each peer gets its own blocking wrapper
  sharing the pool's connection lifecycle.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for the fan-out pattern
  ("which applications are running on every cluster member?").
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` (`DistConnectionStats`) for
  observability around long-running monitoring sessions;
  `lifecycle_events()` returns a `DistConnectionEvent` stream
  for reacting to disconnect / reconnect in supervisor-style
  callers.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.

This crate installs no peer-side state, so the `erly-anchor`
cleanup-on-disconnect pattern is not relevant here.
