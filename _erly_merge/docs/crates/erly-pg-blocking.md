# erly-pg-blocking

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-pg`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-blocking`, `erly-erldist`,
`erly-erldist-blocking`)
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
  multiple BIF families or wiring a non-default transport (TLS,
  bespoke). Bypasses `connect` when the caller already holds
  an authenticated adapter + Rpc; useful for multi-family
  wrappers that chain several client constructors on a single
  connection. Also the entry point tests use to drive the
  lifecycle through a recording `MockAdapter`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_pg_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `PgClient` itself
  without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5); `Node::start_pg_blocking` borrows a
  real local pid from the Node's `ProcessRegistry`, wires
  this client to the Node-owned adapter, and returns
  `(PgClient, Pid)` so the caller can `recv` on the mailbox.
  See *Identity sources* below.
- Five typed methods, one per BIF -- three queries
  (`which_groups`, `get_members`, `get_local_members`) and two
  membership mutations (`join`, `leave`) -- each of which encodes
  its arguments via the sans-io sibling's encoder, drives the
  RPC round trip, and decodes the reply via the sibling's
  decoder. `leave` returns `LeaveOutcome::{Left, NotJoined}`.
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
  (see `docs/by-design.md`). Mode-A initiator-only callers
  with no `erly-node-blocking` use this path. This is the only
  constructor shipping today.

- **Node-bound** (`Node::start_pg_blocking`, **shipped**; hosted on
  `erly-node-blocking` per ADR 0025). When a caller is running
  a `erly_node_blocking::Node`, the Node-bound constructor
  borrows a real local pid from the Node's `ProcessRegistry`,
  binds this client to it, and returns the pid to the caller
  so they can `recv` on the mailbox. Reply routing lands in a
  real mailbox; `group_leader: self_pid` becomes meaningful (IO
  arrives as messages, not silent drops); peer-side
  `process_info(Pid, ...)` sees a real live pid.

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
- The five blocking methods that drive each BIF round trip
  through an `Adapter`.
- The five blocking-only `PgClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`) plus the
  three codec variants (`BadRpc`, `UnexpectedReply`, `DecodeMember`)
  lifted for top-level visibility.
- `From<PgError> for PgClientError` so codec errors flatten
  naturally into the blocking error during `?` propagation.

The blocking methods take their scope and group arguments through
the codec's wire shape: scopes are atoms, groups are arbitrary
`Term`. Callers calling against the default scope use
`default_scope()`, which is re-exported at the crate root.
`join` and `leave` consume `impl IntoIterator<Item = Pid>` so
single or streamed owned pids do not require an intermediate vector.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `default_scope`, `LeaveOutcome`, `PgError`, `TermDescription`
  (from `erly-pg`).
- `ConnectOptions`, `DistBlockingError`, `DistConnection` (from
  `erly-erldist-blocking`) -- `DistBlockingError` is the `Connect` error
  payload; `DistConnection` is what the client's own generic parameter
  defaults to; the rest is the connection vocabulary `connect` takes.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the
  `with_adapter` argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the
  codec error type all live in `erly-pg`. Adding any of those
  here would re-introduce the conflation ADR 0017 split apart.
- **Subscriptions.** `monitor_scope`, `monitor`, and `demonitor` bind
  the subscription to the calling BEAM process and its mailbox. The
  short-lived remote worker used by `rpc:call` exits after the initial
  snapshot, causing OTP to remove the subscription. Supporting this
  surface requires a dedicated long-lived peer bridge and event
  stream, not blocking wrappers around this point-query client.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Tokio / async drive loop.** Out of domain for this crate;
  the tokio sibling `erly-pg-tokio` is `Status: ready` per
  ADR 0028 / ADR 0029. The blocking `Adapter` trait covers
  this crate; the `AsyncAdapter` sibling (ADR 0030) backs the
  tokio variant.

## Definition of done for v0.1

- The five methods (`which_groups`, `get_members`,
  `get_local_members`, `join`, `leave`) work end-to-end against a
  real OTP node (realotp integration test).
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
as the rest of the live-node blocking family.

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
  `tests/reply_unwrapping.rs` (15 tests)): drive each
  blocking method through `erly_otp_harness::mock::MockAdapter`
  with canned replies; assert lifecycle invariants and reply-shape
  envelopes. Pure decoder edge-cases live next to the codec in
  `erly-pg::tests::decoding`; this crate covers the
  blocking-client surface.
- **Real-OTP integration test** (`tests/realotp.rs`, 1 test,
  self-skips via `OtpFixture::start` when `epmd`/`erl` are
  absent): runs the five BIFs end-to-end against an ephemeral
  `erl` node from `erly-otp-harness::OtpFixture`. The default
  `pg` scope is started by the kernel app (`start_pg` setting in
  `OtpNodeSpec`'s default args). The boot eval joins a transient
  process into a known group; the test queries
  `which_groups` / `get_members` / `get_local_members`, then drives
  a mutation round-trip through the client's own `join` / `leave`
  (a peer-local pid joined into a fresh group, observed via
  `get_members`, then `leave` returning `Left` and, on repeat,
  `NotJoined`). Per ADR 0016 (adapter-crate oracle carve-out), no
  separate oracle file; the codec sibling's pure-function tests pin
  the wire shape.
- **Inline error tests** (`src/error.rs`, 9 tests): per-variant
  `Display` and `From` impl coverage for `PgClientError`,
  including `from_pg_error_lifts_bad_rpc`,
  `from_pg_error_flattens_unexpected_reply`,
  `from_pg_error_flattens_decode_member`, and
  `connect_error_displays_source_message`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All five BIF methods take `&mut self`, so shared
access across threads requires wrapping in `Arc<Mutex<PgClient>>`
-- but moving a `PgClient` to another thread is safe.

## Open questions

1. **Connection re-use across multiple `XBlocking` families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one `XBlocking` per family. A
   shared-connection abstraction earns its place when a
   caller surfaces multi-wrapper composition; not earned at
   v0.1.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest
  of the live-node blocking family. v0.1 keeps the connection-
  owning shape for symmetry; a borrowed-connection abstraction
  earns its place when a caller surfaces.
  `erly-cluster::Session<'a, A>` is the borrowed-adapter
  alternative for that caller profile; the two shapes are
  first-class and coexist.
- **Error wrapping over flattening.** `PgClientError` has its
  own variants (`BadRpc`, `UnexpectedReply`, `DecodeMember`)
  that mirror the codec's `PgError` rather than carrying a
  `Codec(PgError)` wrapper. `From<PgError>` flattens at the
  boundary so call sites use `?` naturally. Per ADR 0017's
  API-stability commitment, the shape matches the rest of
  the live-node blocking family.
