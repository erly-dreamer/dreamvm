# erly-sys-blocking

Status: ready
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
  `(SysClient, Pid)` so the caller can `recv` on the mailbox.
  See *Identity sources* below.
- Typed methods for `get_status`, `get_state`, `log`, `trace`,
  `trace_with_timeout`, `get_log`, `statistics`, `suspend`,
  `resume`, `terminate`, `no_debug`, `change_code`, and `remove`,
  each of which encodes its
  arguments via the sans-io sibling's encoder, drives the RPC
  round trip, and decodes the reply via the sibling's decoder.
  Every process operation also has a `_with_timeout` companion
  that sets OTP's peer-side system-message deadline independently
  of this client's distribution round-trip timeout.
- `get_status_many(&mut self, names: impl IntoIterator<Item = Term>) ->
  Vec<Result<SysStatus, SysClientError>>` -- sequential batched dispatch
  over owned names; per-entry errors are isolated in the returned `Vec`
  rather than aborting the batch.
- `SysClientError` -- the blocking error type, with eleven variants
  covering both codec-side failures (re-surfaced via
  `From<SysError>`: `BadRpc`, `UnexpectedReply`, `DecodeStatus`,
  `DecodeStatistics`, `MissingStatisticsKey`, `ChangeCodeFailed`)
  and blocking-only failures (`Connect`, `Adapter`, `RpcTimeout`,
  `NodeDown`, `ZeroCreation`).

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
  (see `docs/by-design.md`). Mode-A initiator-only callers
  with no `erly-node-blocking` use this path. The
  `with_adapter` constructor on this same type covers the
  pre-authenticated-adapter case (ADR 0024); the Node-bound
  counterpart below covers the hosted-Node case.

- **Node-bound** (`Node::start_sys_blocking`, **shipped**;
  hosted on `erly-node-blocking` per ADR 0025). When a
  caller is running a `erly_node_blocking::Node`, the Node-bound
  constructor borrows a real local pid from the Node's
  `ProcessRegistry`, binds this client to it, and returns the
  pid to the caller so they can `recv` on the mailbox.
  Reply routing lands in a real mailbox; `group_leader:
  self_pid` becomes meaningful (IO arrives as messages, not
  silent drops); peer-side `process_info(Pid, ...)` sees a
  real live pid.

The two constructors share the rest of the public surface; the
typed BIF methods and the error type are identical on either
path. State-machine logic does not branch on which constructor
was used.

## Scope

This crate adds no new BIF coverage beyond `erly-sys` -- it is
the I/O adapter for the codec, plus a re-export of the codec's
public surface so callers do not need a second dep just to
name the codec types (see "What this crate adds" below). The
full BIF coverage, behavioural guarantees, type rationale,
performance budget, test strategy, and design notes live in
`docs/crates/erly-sys.md`. The shared content is deliberately
not duplicated here: the codec doc is the authority.

What this crate adds on top of the codec:

- The `SysClient` type and its `connect` constructor.
- `with_adapter(adapter: A, rpc: Rpc, peer_info: PeerInfo) -> Self` --
  non-connecting constructor; used by tests with `MockAdapter` and by
  callers that bring their own pre-established adapter (TLS, bespoke
  transport).
- Per-client RPC timeout accessors: `rpc_timeout() -> Duration`
  and `set_rpc_timeout(Duration)` (default 5 s; applies to every
  blocking method).
- The ten blocking BIF methods (`get_status`, `get_state`, `log`,
  `statistics`, `suspend`, `resume`, `terminate`, `no_debug`,
  `change_code`, `remove`) that drive each round trip through an
  `Adapter`.
- `get_status_many` -- sequential-dispatch batch wrapper over owned
  names; per-entry error isolation via `Vec<Result<...>>`.
- The five blocking-only `SysClientError` variants (`Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`).
- `From<SysError>` so codec errors flatten naturally into the
  blocking error during `?` propagation.
- A re-export of the codec's typed shapes (`LogFlag`,
  `StatisticsFlag`, `TermDescription`, etc.) so callers compose
  against this crate alone without pulling `erly-sys` as a second
  dep (the ADR 0017 API-stability commitment). The codec's
  `encode_*` / `parse_*` functions and its `name_local` /
  `name_pid` term builders are not re-exported.

The blocking methods take their `name`, `flag`, etc. arguments
through the codec's wire shape: `name` is arbitrary `Term` per
the OTP type definition; `flag` arguments use the codec's typed
`LogFlag` and `StatisticsFlag` enums.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root -- including the types reachable one
step further in, as a public field or variant payload of a type the
client itself hands over -- so nobody needs a second dependency to
spell something they were given (`cargo xtask check-reexports`
enforces the first step of that; the second is reviewed).

- The `erly-sys` codec surface, including `DateTime` -- the type of
  `Statistics::start_time` and `Statistics::current_time`, so matching
  on a field of the `StatisticsReply` this crate returns needs it.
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

### Out of domain

- **Sans-io codec.** Encoders, decoders, typed shapes, and the
  codec error type all live in `erly-sys`. Adding any of those
  here would re-introduce the conflation ADR 0017 split apart.
- **Wire-format hardening / DoS resistance.** Per the trust
  model: this crate trusts its peer is cookie-authenticated.
  Adversarial-input handling is not a goal.
- **Async surface.** Lives in the `erly-sys-tokio` crate
  (shipped; ADR 0028); out of domain for this blocking crate.

### Known gaps (in-domain, not yet done)

- **Real-OTP integration coverage for the four newly-shipped
  mutation methods** (`terminate`, `no_debug`, `change_code`,
  `remove`). `tests/realotp.rs` currently exercises the original
  six methods end-to-end against `code_server`. The four new
  methods have codec-level (`erly-sys::tests::{encoding,decoding}`)
  and mock-adapter reply-unwrapping coverage but no live-BEAM
  differential yet -- extending `realotp.rs` needs a session with
  BEAM access to write and verify against a real node.
  *Trigger:* the next chunk that runs BEAM-backed gates against
  this crate.

### Deferred (inherited from the codec, with engineering reason)

- **`sys:replace_state/2,3` and `sys:install/2,3`.** Both take a
  `dbg_fun()` / `StateFun` closure argument that a Rust caller
  cannot construct to cross the dist wire. See
  `docs/crates/erly-sys.md`'s *Deferred* section for the full
  reasoning and OTP source citations; this wrapper inherits the
  codec's deferral (there is nothing for this crate to wrap until
  the codec ships an encoder/decoder pair).

## Definition of done for v0.1

- All six original methods (`get_status`, `get_state`, `log`,
  `statistics`, `suspend`, `resume`) work end-to-end against a
  real OTP node (realotp integration test). The four
  BIF-codec-mutation-gap methods (`terminate`, `no_debug`,
  `change_code`, `remove`) have encoder/decoder unit tests and
  mock-adapter reply-unwrapping coverage; realotp coverage is a
  Known gap (see above) pending a BEAM-backed session.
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
the rest of the live-node blocking family.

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
  on. Per ADR 0016 (adapter-crate oracle carve-out), no separate
  oracle file; the wire-format oracle lives in `erly-sys` and `erly-etf`.

## Runtime stance

`Send + Sync` (all fields are `Send + Sync`; no interior
mutability). All BIF methods take `&mut self`, so shared access
across threads requires wrapping in `Arc<Mutex<SysClient>>` -- but
moving a `SysClient` to another thread is safe. Matches the rest of
the live-node blocking family.

## Open questions

1. **Connection re-use across multiple `XLive` families.** A
   tool builder driving cluster-style queries across multiple
   BIF families currently builds one `XLive` per family. A
   shared-connection abstraction earns its place when a caller
   surfaces multi-wrapper composition; not earned at v0.1.
2. **Process-walk composition.** Given a `which_children` result
   from `erly-supervisor-blocking`, walking each child pid through
   `SysClient::get_status` is a natural composition. A helper
   that takes `&[Pid]` and returns `Vec<SysStatus>` would
   amortise some setup cost. Earns its place when a
   cluster-explorer or HCR-safety caller surfaces a concrete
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
  of the live-node blocking family. v0.1 keeps the
  connection-owning shape for symmetry.
- **Error wrapping over flattening.** `SysClientError` has its
  own variants (`BadRpc`, `UnexpectedReply`, `DecodeStatus`,
  `DecodeStatistics`, `MissingStatisticsKey`) that mirror the
  codec's `SysError` rather than carrying a `Codec(SysError)`
  wrapper. `From<SysError>` flattens at the boundary so call
  sites use `?` naturally. `BadRpc` and `UnexpectedReply` map
  1:1 from the codec, preserving the signal distinction
  (transient remote failure vs. protocol violation).
- **`get_state` preserves badrpc-shaped state.** OTP permits any
  callback state term. Legacy rex failures use the same
  `{badrpc, Reason}` shape, so this one open-result method returns
  that tuple unchanged. Other methods retain normal `BadRpc`
  lifting, and transport failures remain client errors.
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

This crate ships `suspend` / `resume` / `terminate` / `no_debug`
/ `change_code` / `remove` (lifecycle and debug-state mutation)
and the `On` / `Off` / `OnLast` / `Print` flag arms of `log` /
`statistics` (debug-state mutation), all of which change
peer-side state with no built-in dead-man's-switch. A caller
that leaves a target suspended, or leaves debug flags enabled
and then disconnects, leaves the peer in that state. `terminate`
is fire-and-forget (asynchronous by OTP design) so there is no
"undo" even in principle. Compose with `erly-anchor`'s
linked-anchor pattern to ensure the mutation is rolled back on
disconnect where recovery is meaningful.
