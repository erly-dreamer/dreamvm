# erly-sys-blocking

Status: ready (v0.1, ADR 0017 pair, widened with destructive verbs)
Release: v0.1
Layer: 5 (depends on `erly-sys`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-erldist`, `erly-erldist-blocking`)
Peer-OTP: 26.0+ (inherits from `erly-sys`)

## What this crate is

The blocking client half of ADR 0017's sans-io / -blocking pair for the
OTP `sys` module. Pairs with `erly-sys` (the sans-io codec,
layer 4); this crate owns the connection-driving wrapper:

- `SysClient<A: Adapter>` -- a connection-owning client generic
  over the `erly-erldist::Adapter` trait (re-exported via
  `erly-erldist-blocking`).
- `SysClient::connect(local, peer, cookie, options)` -- performs
  the EPMD lookup + dist handshake + local-caller synthesis,
  returning a ready-to-use client. The **standalone**
  constructor per ADR 0022; fabricates a `self_pid`.
- **Node-bound construction** lives on the host crate as
  [`Node::start_sys_blocking`](erly-node-blocking.md), per ADR 0025.
  The Node-bound entry point cannot live on `SysClient` itself
  without violating the layer rule (`erly-node-blocking` is layer 7,
  this crate is layer 5); `Node::start_sys_blocking` borrows a
  real local pid from the Node's `ProcessRegistry`, wires this
  client to the Node-owned adapter, and returns
  `(SysClient, Pid)` so the consumer can `recv` on the mailbox.
  See *Identity sources* below.
- Six typed methods, one per BIF (`get_status`, `get_state`,
  `log`, `statistics`, `suspend`, `resume`), each of which
  encodes its arguments via the sans-io sibling's encoder, drives
  the RPC round trip, and decodes the reply via the sibling's
  decoder.
- `SysClientError` -- the blocking error type, with ten variants
  covering both codec-side failures (re-surfaced via
  `From<SysError>`: `BadRpc`, `UnexpectedReply`, `DecodeStatus`,
  `DecodeStatistics`, `MissingStatisticsKey`) and blocking-only
  failures (`Connect`, `Adapter`, `RpcTimeout`, `NodeDown`,
  `ZeroCreation`).

Per ADR 0017, the sans-io codec is `erly-sys`. Tool builders
that want only the encoders / decoders without the I/O stack
compose against that crate directly.

Reference: `lib/stdlib/src/sys.erl`.

## Identity sources

Per ADR 0022, every client-style crate that synthesises caller
identity exposes two constructors -- one for the **standalone**
shape (no `erly-node-blocking` present; identity is fabricated) and one
for the **Node-bound** shape (a hosting `erly-node-blocking`'s
`ProcessRegistry` is the source of truth for the local pid).

- **Standalone** (`SysClient::connect`). The constructor above
  synthesises a fabricated `self_pid` against the supplied
  `LocalCaller`. The pid is never registered with any peer,
  serves only as the originator-slot value the wire format
  demands, and inherits the `block_call` Gleader divergence
  (see `docs/by-design.md`). Mode-A initiator-only consumers
  with no `erly-node-blocking` use this path. This is the only
  constructor shipping today.

- **Node-bound** (`Node::start_sys_blocking`, anticipated;
  hosted on `erly-node-blocking` per ADR 0025). When a
  consumer is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the consumer so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid. Lands when the first Node-hosted consumer
  materialises (likely Wave-4 alongside `erly-node-blocking`'s
  buildout).

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds no new BIF coverage beyond `erly-sys` -- it is
the I/O adapter for the codec, plus a re-export of the codec's
public surface so consumers do not need a second dep just to
name the codec types (see "What this crate adds" below). The
full BIF coverage, behavioural guarantees, type rationale,
performance budget, test strategy, and design notes live in
`docs/crates/erly-sys.md`. The shared content is deliberately
not duplicated here: the codec doc is the authority.

What this crate adds on top of the codec:

- The `SysClient` type and its `connect` constructor.
- The six blocking methods that drive each BIF round trip through
  an `Adapter`.
- The five blocking-only `SysClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
- `From<SysError>` so codec errors flatten naturally into the
  blocking error during `?` propagation.
- A re-export of the codec's public surface (`LogFlag`,
  `StatisticsFlag`, `TermDescription`, the parse / encode
  functions, etc.) so consumers compose against this crate alone
  without pulling `erly-sys` as a second dep (the ADR 0017
  API-stability commitment).

The blocking methods take their `name`, `flag`, etc. arguments
through the codec's wire shape: `name` is arbitrary `Term` per
the OTP type definition; `flag` arguments use the codec's typed
`LogFlag` and `StatisticsFlag` enums.

## Out of scope

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the
  codec error type all live in `erly-sys`. Adding any of those
  here would re-introduce the conflation ADR 0017 split apart.
- **Mutating `sys` operations.** Inherited from `erly-sys` --
  this crate is the blocking half of a read-only query pair.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Async surface.** Lives in the future `erly-sys-tokio`
  crate (ADR 0028); out of domain for this blocking crate.

### Deferred (with engineering reason)
- **Batched `get_status` across a process set.** A helper that
  issues `get_status` against every process in a name-registered
  set (e.g. all children of a supervisor returned by a prior
  `which_children`) would amortise RPC round-trip cost for
  process-walking consumers. A forensic or dashboard tool walking
  an entire supervisor tree would need this to avoid per-pid
  connection overhead. *Engineering reason:* the method signature
  is `fn get_status_many(&mut self, names: &[Term]) -> Vec<Result<SysStatus, SysClientError>>`
  -- a sequential dispatch loop over the existing `get_status`
  method with per-entry error isolation. OTP exposes no batched
  BIF so the implementation is a blocking loop, not a protocol
  change. Bounded work; no new deps. *Trigger:* a focused code
  chunk that adds the method, documents the sequential-dispatch
  semantics, and adds unit tests covering the mixed-success /
  mixed-error path.

## Definition of done for v0.1

- All six methods (`get_status`, `get_state`, `log`,
  `statistics`, `suspend`, `resume`) work end-to-end against a
  real OTP node (realotp integration test).
- Mock-adapter lifecycle tests confirm: reentrant in sequence,
  no extra envelopes on drop, connection remains usable after a
  decoder error, `MockAdapter::failing()` surfaces as
  `SysClientError::Adapter`, `MockAdapter::dropping_after_send`
  surfaces as `NodeDown` (the `Status::Unknown -> NodeDown`
  routing path is exercised).
- Reply-unwrapping tests cover the happy and malformed paths
  for each BIF (including `LogReply::Ok` vs
  `LogReply::Events(_)` and `StatisticsReply::NoStatistics` vs
  `StatisticsReply::Stats(_)`).
- `From<SysError>` flattens each codec variant into the
  matching blocking variant.
- All five workspace gates green.
- Scope-doc Status = `ready`, table row + ADR 0017 reference in
  `02-roadmap.md`.

## Trust model

Inherits from `erly-erldist-blocking`'s peer model: the peer
has presented a valid cookie at handshake time. Same posture as
the rest of the phase-9.5 blocking family.

## Performance budget

Per-call overhead dominated by the underlying RPC round trip
(sub-millisecond on loopback, tens of milliseconds on a typical
LAN). Crate-local work -- envelope construction (sans-io
sibling) + decode (sans-io sibling) + drive loop (this crate)
-- is microseconds. Benchmarks not earned (deferred-with-trigger
per ADR 0015).

## Test strategy

- **Mock-adapter unit / lifecycle tests** (`tests/lifecycle.rs`,
  `tests/reply_unwrapping.rs`): drive each live method through
  `erly_otp_harness::mock::MockAdapter` with canned replies;
  assert lifecycle invariants and reply-shape envelopes. Pure
  decoder edge-cases live next to the codec in
  `erly-sys::tests::decoding`; this crate covers the
  blocking-driven surface.
- **Real-OTP integration test** (`tests/realotp.rs`): runs the
  six BIFs end-to-end against an ephemeral `erl` node from
  `erly-otp-harness::OtpFixture`. The realotp test queries
  `code_server`, which is always present on every OTP node
  (started by the kernel application) and implements the sys
  protocol directly (not a gen_server). The test asserts:
  `get_status(code_server)` returns a `SysStatus` with
  `module = code_server` and `sys_state = Running` (pdict /
  debug / misc are preserved as opaque `Term` and shape-checked
  only structurally -- their contents are not pinned because
  code_server's pdict may legitimately be empty);
  `get_state(code_server)` returns a non-`Nil` term;
  `log(code_server, Get)` returns `Events(_)` or `Ok`
  (code_server's blanket `{debug, _What}` handler returns bare
  `ok` regardless of flag per code_server.erl line 238; a
  well-behaved gen_server would return `Events(_)` per sys.erl
  line 1042); `statistics(code_server, Get)` returns either
  `NoStatistics` or `Stats(_)` depending on whether stats are
  on. Per ADR 0016, no separate oracle file.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<SysClient>>` -- but
moving a `SysClient` to another thread is safe. Matches the rest of
the phase-9.5 blocking family.

## Open questions

1. **Connection re-use across multiple `XLive` families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one `XLive` per family. A
   shared-connection abstraction earns its place when a consumer
   surfaces multi-wrapper composition; not earned at v0.1.
2. **Process-walk composition.** Given a `which_children` result
   from `erly-supervisor-blocking`, walking each child pid through
   `SysClient::get_status` is a natural composition. A helper
   that takes `&[Pid]` and returns `Vec<SysStatus>` would
   amortise some setup cost. Earns its place when a
   cluster-explorer or HCR-safety consumer surfaces a concrete
   walk need.
3. **Realotp choice of target gen_server.** `code_server` is
   used because it is always present and has a non-trivial
   state, but the test cannot assert specific state shape (only
   structural properties). If a more-deterministic target
   surfaces (e.g. a freshly-started ephemeral gen_server with
   known initial state), the test could pin tighter assertions
   on `get_state`'s payload.

## Notes on design choices

- **Connection-owning, not borrowing.** Same call as the rest
  of the phase-9.5 blocking family. v0.1 keeps the
  connection-owning shape for symmetry.
- **Error wrapping over flattening.** `SysClientError` has its
  own variants (`BadRpc`, `UnexpectedReply`, `DecodeStatus`,
  `DecodeStatistics`, `MissingStatisticsKey`) that mirror the
  codec's `SysError` rather than carrying a `Codec(SysError)`
  wrapper. `From<SysError>` flattens at the boundary so call
  sites use `?` naturally. `BadRpc` and `UnexpectedReply` map
  1:1 from the codec, preserving the signal distinction
  (transient remote failure vs. protocol violation).
- **realotp test uses `code_server`, not a custom gen_server.**
  Starting a custom gen_server would require either a callback
  module file or a complex inline eval expression.
  `code_server` is always present and always has state, which
  is exactly the properties the test needs. The tradeoff is
  that we cannot assert specific state values; we assert
  structural properties instead.

## Cross-references

Foundation primitives this blocking crate composes with:

- **Adapter trait.** Canonical at `erly-erldist` (sans-io
  tier, next to `DistMessage` / `DistEvent`); concrete impls
  in `erly-erldist-blocking::DistConnection` (plaintext) and
  `erly-erldist-tls-blocking::TlsDistConnection` (TLS).
  `SysClient` is generic over the trait, so either transport
  works without code change at the call site.
- **Multi-peer.** Drive multiple `SysClient` instances from a
  `erly-dist-pool-blocking::Pool` for cluster-wide gen_server-state
  snapshots. Each peer gets its own blocking wrapper sharing the
  pool's connection lifecycle.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer
  discovery; `erly-cluster-fanout` for "snapshot
  `code_server`'s state on every cluster member at once."
- **Connection health.** `DistConnection::health_check` and
  `DistConnection::stats` for observability around long-running
  inspection sessions; `lifecycle_events()` returns a
  `DistConnectionEvent` stream for reacting to disconnect /
  reconnect.
- **Backpressure.** `DistConnection::send_blocking` for
  OTP-faithful sender suspension when the dist port is busy.

This crate's read-only BIFs install no peer-side state, so the
`erly-anchor` cleanup-on-disconnect pattern is not relevant
for `SysClient` itself. A consumer that wires `sys:log(_, true)`
or `sys:statistics(_, true)` (currently out of scope -- both
mutate the target gen_server's debug flags) would want anchor
to ensure the flag is cleared on disconnect.
