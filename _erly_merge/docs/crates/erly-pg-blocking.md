# erly-pg-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-pg`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-pg`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the
OTP `pg` process-groups module. Pairs with `erly-pg` (the
sans-io codec, layer 4); this crate owns the
connection-driving wrapper:

- `PgClient<A: Adapter>` -- a connection-owning client generic
  over the `erly-erldist::Adapter` trait (re-exported via `erly-erldist-blocking`).
- `PgClient::connect(local, peer, cookie, options)` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis,
  returning a ready-to-use client. The **standalone**
  constructor per ADR 0022; fabricates a `self_pid`.
- `PgClient::with_adapter(adapter, rpc, peer_info)` --
  ADR-0024 constructor for sharing an existing adapter across
  multiple BIF families. Bypasses `connect` when the consumer
  already holds an authenticated adapter + Rpc; useful for
  multi-family wrappers that chain several client constructors
  on a single connection. `#[doc(hidden)]`; not intended for
  production callers.
- **Node-bound construction** lives on the host crate as
  [`Node::start_pg_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `PgClient` itself
  without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5); `Node::start_pg_blocking` borrows a
  real local pid from the Node's `ProcessRegistry`, wires
  this client to the Node-owned adapter, and returns
  `(PgClient, Pid)` so the consumer can `recv` on the mailbox.
  See *Identity sources* below.
- Three typed methods, one per BIF (`which_groups`,
  `get_members`, `get_local_members`), each of which encodes
  its arguments via the sans-io sibling's encoder, drives the
  RPC round trip, and decodes the reply via the sibling's
  decoder.
- `PgClientError` -- the blocking error type, with eight variants
  covering both codec-side failures (re-surfaced via
  `From<PgError>`) and blocking-only failures (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`). Includes `BadRpc` lifted
  from the codec so remote crash envelopes are visible at the top
  level.

Per ADR 0017, the sans-io codec is `erly-pg`. Tool builders
that want only the encoders / decoders without the I/O stack
compose against that crate directly.

This crate is the blocking client half of the `erly-pg` capability
triplet (ADR 0029). The sans-io codec is `erly-pg`; the tokio sibling
is `erly-pg-tokio` (Status: ready). All three share the same wire
shape and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, group-leader handling,
test strategy).

Reference: `lib/kernel/src/pg.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`PgClient::connect`). The constructor above
  synthesises a fabricated `self_pid` against the supplied
  `LocalCaller`. The pid is never registered with any peer,
  serves only as the originator-slot value the wire format
  demands, and inherits the `block_call` Gleader divergence
  (see `docs/by-design.md`). Mode-A initiator-only consumers
  with no `erly-node-blocking` use this path. This is the only
  constructor shipping today.

- **Node-bound** (`Node::start_pg_blocking`, queued; hosted on
  `erly-node-blocking` per ADR 0025). When a consumer is running
  a `erly_node_blocking::Node`, the Node-bound constructor
  borrows a real local pid from the Node's `ProcessRegistry`,
  binds this client to it, and returns the pid to the consumer
  so they can `recv` on the mailbox. Reply routing lands in a
  real mailbox; `group_leader: self_pid` becomes meaningful (IO
  arrives as messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid. The
  `NodePeerHandle` adapter-borrow primitive is shipped and
  driving the pilot pair (`Node::start_rpc` /
  `Node::start_process_info_blocking`); the per-family methods
  land via the `Node::start_X_blocking sweep` entry in
  `docs/process/backlog.md`.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds nothing to the BIF family that `erly-pg` does
not already cover -- it is the I/O adapter for the codec, no
more. The full BIF coverage, behavioural guarantees, type
rationale, performance budget, test strategy, and design notes
live in `docs/crates/erly-pg.md`. The shared content is
deliberately not duplicated here: the codec doc is the
authority.

What this crate adds on top of the codec:

- The `PgClient` type and its `connect` constructor.
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The three blocking methods that drive each BIF round trip
  through an `Adapter`.
- The five blocking-only `PgClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus `BadRpc`
  lifted from the codec for top-level visibility.
- `From<PgError> for PgClientError` so codec errors flatten
  naturally into the blocking error during `?` propagation.

The blocking methods take their scope and group arguments through
the codec's wire shape: scopes are atoms, groups are arbitrary
`Term`. Consumers calling against the default scope use
`erly_pg::default_scope()` (re-exported from this crate).

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the
  codec error type all live in `erly-pg`. Adding any of those
  here would re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Tokio / async drive loop.** Out of domain for this crate;
  the tokio sibling `erly-pg-tokio` is `Status: ready` per
  ADR 0028 / ADR 0029. The blocking `Adapter` trait covers
  this crate; the `AsyncAdapter` sibling (ADR 0030) backs the
  tokio variant.

### Deferred (with engineering reason)

- **`Node::start_pg_blocking` constructor.** Per ADR 0025, the
  Node-bound entry point lives on `erly-node-blocking` rather
  than `PgClient`. The adapter-borrow primitive
  (`NodePeerHandle`, `crates/erly-node-blocking/src/client_host.rs`)
  is shipped and `Node::start_rpc` /
  `Node::start_process_info_blocking` already ride it as the
  pilot pair. Engineering reason: the remaining ~17 families
  land as one coherent sweep, not per-family -- queued as the
  `Node::start_X_blocking sweep (ADR 0025)` entry in
  `docs/process/backlog.md`. **Trigger:** the focused sweep
  pass scheduled on that backlog entry.

## Definition of done for v0.1

- The three methods (`which_groups`, `get_members`,
  `get_local_members`) work end-to-end against a real OTP node
  (realotp integration test).
- Mock-adapter lifecycle tests confirm: reentrant in sequence,
  no extra envelopes on drop, connection remains usable after
  a decoder error.
- Reply-unwrapping tests cover the happy and malformed paths
  for each BIF.
- `From<PgError>` flattens each codec variant into the matching
  blocking variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference
  in `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer
has presented a valid cookie at handshake time. Same posture
as the rest of the phase-9.5 blocking family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io
sibling) + decode (sans-io sibling) + drive loop (this crate)
-- is microseconds. Benchmarks not earned (deferred-with-
trigger per ADR 0015: trigger is a workload that issues
thousands of pg queries per second).

## Test strategy

- **Mock-adapter unit / lifecycle tests**
  (`tests/lifecycle.rs` (6 tests),
  `tests/reply_unwrapping.rs` (12 tests)): drive each
  blocking method through `erly_otp_harness::mock::MockAdapter`
  with canned replies; assert lifecycle invariants and reply-shape
  envelopes. Pure decoder edge-cases live next to the codec in
  `erly-pg::tests::decoding`; this crate covers the
  blocking-client surface.
- **Real-OTP integration test** (`tests/realotp.rs`, 1 test,
  self-skips via `OtpFixture::start` when `epmd`/`erl` are
  absent): runs the three BIFs end-to-end against an ephemeral
  `erl` node from `erly-otp-harness::OtpFixture`. The default
  `pg` scope is started by the kernel app (`start_pg` setting in
  `OtpNodeSpec`'s default args). The test joins a transient
  process into a known group via `erpc:call(Node, pg, join, [...])`,
  queries `which_groups` / `get_members` / `get_local_members`,
  and asserts the expected shape. Per ADR 0016 (adapter-crate oracle
  carve-out), no separate oracle file; the codec sibling's
  pure-function tests pin the wire shape.
- **Inline error tests** (`src/error.rs`, 8 tests): per-variant
  `Display` and `From` impl coverage for `PgClientError`,
  including `from_pg_error_lifts_bad_rpc`,
  `from_pg_error_flattens_unexpected_reply`,
  `from_pg_error_flattens_decode_member`, and
  `connect_error_displays_source_message`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All three BIF methods take `&mut self`, so shared
access across threads requires wrapping in `Arc<Mutex<PgClient>>`
-- but moving a `PgClient` to another thread is safe.

## Open questions

1. **Connection re-use across multiple `XBlocking` families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one `XBlocking` per family. A
   shared-connection abstraction earns its place when a
   consumer surfaces multi-wrapper composition; not earned at
   v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest
  of the phase-9.5 blocking family. v0.1 keeps the connection-
  owning shape for symmetry; a borrowed-connection abstraction
  earns its place when a consumer surfaces.
  `erly-cluster::Session<'a, A>` is the borrowed-adapter
  alternative for that consumer profile; the two shapes are
  first-class and coexist.
- **Error wrapping over flattening.** `PgClientError` has its
  own variants (`UnexpectedReply`, `DecodeMember`, `RpcEncode`)
  that mirror the codec's `PgError` rather than carrying a
  `Codec(PgError)` wrapper. `From<PgError>` flattens at the
  boundary so call sites use `?` naturally. Per ADR 0017's
  API-stability commitment, the shape matches the rest of
  the phase-9.5 blocking family.
