# erly-pg-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-pg`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`;
same-layer DAG over `erly-erldist-tokio` per ADR 0009)
Peer-OTP: 26.0+ (inherits from `erly-pg`)

## What this crate is

The async tokio client half of the ADR-0029 capability triplet for OTP's
`pg` process-groups BIFs. Pairs with the sans-io codec in `erly-pg`: the
codec owns the wire shapes and decoders; this crate owns the async
connection-driving client.

A tool builder calls `PgClient::connect(...).await` and gets typed process-
group information back without hand-assembling RPC envelopes or per-reply
term decoding. Five async methods cover the `pg` query + membership-mutation
surface:

- `which_groups(scope)` -- list of group names known in the scope.
- `get_members(scope, group)` -- all pids across the cluster in the group.
- `get_local_members(scope, group)` -- pids on the peer node only.
- `join(scope, group, pids)` -- add pids to a group (returns `()`).
- `leave(scope, group, pids)` -- remove pids from a group (returns
  `LeaveOutcome::{Left, NotJoined}`). Both mutations require the pids to be
  local to the peer node (OTP's `ensure_local`); a non-local pid surfaces as
  `BadRpc { {nolocal, _} }`.

Caller profile: same as `erly-pg` -- deployment tooling, cluster-topology
dashboards, HCR safety checks. The tokio client serves the same caller
profile as the blocking sibling but in an async runtime context; both are
available per ADR 0029.

This crate is the tokio client half of the `erly-pg` capability triplet.
The sans-io codec is `erly-pg`; the blocking sibling client is
`erly-pg-blocking`. All three share the same wire shapes and method names.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, group-leader handling,
test strategy).

Reference: `lib/kernel/src/pg.erl`.

## Scope

### Crate-wide shape

One struct (`PgClient<A: AsyncAdapter + Send + 'static>`), two entry-point
constructors, five async BIF-wrapper methods, two timeout accessors, one
peer accessor, one graceful shutdown method, and one error type
(`PgClientError`).

### Entry points

- **`PgClient::connect(local, peer, cookie, options).await`** --
  standalone Mode-A caller per ADR 0022. Performs EPMD lookup + dist
  handshake via `erly-erldist-tokio`, fabricates the local caller identity
  from the `HandshakeIdentity`, spawns the inner `AsyncClient` driver task.
  Returns `PgClient<DistConnection>`.
- **`PgClient::with_adapter(adapter, rpc, peer_info)`** -- generic over
  the adapter; ADR-0024 entry point for sharing an adapter across BIF
  families or wiring a non-default transport (TLS, bespoke). Also backs
  the `MockAsyncAdapter` lifecycle tests.
- **`rpc_timeout() -> Duration` / `set_rpc_timeout(Duration)`** -- per-client
  RPC timeout (default 5 s). Applies to every async BIF method.
- **Node-bound construction** lives on the node crate per ADR 0025, not on
  this client. The layer rule prevents this crate at layer 5 from depending
  on `erly-node-tokio` at layer 7; ADR 0025 places the Node-bound constructor
  on the node crate regardless of layer, so a BIF-specific client does not
  grow a Node-typed entry point. The shipped entry point is
  `erly_node_tokio::Node::start_pg_tokio`.

### Async BIF methods

All five methods are `async fn`, taking `&self`. Each encodes via the
codec's encoder, drives the round trip via `AsyncClient::run_rpc`, and
decodes the reply via the codec's decoder. Return types mirror the blocking
sibling:

- `which_groups(&self, scope: Atom) -> Result<Vec<Term>, PgClientError>`
- `get_members(&self, scope: Atom, group: Term) -> Result<Vec<Pid>, PgClientError>`
- `get_local_members(&self, scope: Atom, group: Term) -> Result<Vec<Pid>, PgClientError>`
- `join(&self, scope: Atom, group: Term,
  pids: impl IntoIterator<Item = Pid>) -> Result<(), PgClientError>`
- `leave(&self, scope: Atom, group: Term,
  pids: impl IntoIterator<Item = Pid>) ->
  Result<LeaveOutcome, PgClientError>`

The `which_groups` vs `get_members`/`get_local_members` unknown-scope
asymmetry is in OTP (`pg.erl`), not in this client:

- `which_groups` with an unknown scope surfaces as `BadRpc` (`pg.erl`
  lines 411-413 has no `try`/`catch` around `ets:match`).
- `get_members` and `get_local_members` with an unknown scope return
  `Ok(vec![])` (OTP catches `error:badarg` server-side).

`which_groups` returns every group row OTP reports. Single-node rows normally
have members because OTP deletes empty local rows, but multi-node propagation
can expose transient empty-membership rows; the codec passes them through.

### Error type

`PgClientError` mirrors `PgClientError` from `erly-pg-blocking`, replacing
`DistBlockingError` with `DistTokioError`, adding `DriverGone` for
async-specific driver failure, and adding `SpawnNotNegotiated` for the
spawn-negotiation gate surfaced through the async drive loop. Ten
variants:

```text
pub enum PgClientError {
    Connect(erly_erldist_tokio::DistTokioError),
    Adapter(Box<dyn StdError + Send + Sync>),
    BadRpc { call: &'static str, reason: Box<Term> },
    UnexpectedReply { call: &'static str, term: Box<Term> },
    DecodeMember { call: &'static str, got: TermDescription },
    SpawnNotNegotiated(SpawnNotNegotiated),
    RpcTimeout { call: &'static str },
    NodeDown { call: &'static str, reason: ClosedReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone { call: &'static str },
}
```

`BadRpc`, `UnexpectedReply`, and `DecodeMember` mirror the codec's
`PgError` variants. `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, and
`ZeroCreation` match the blocking sibling. `SpawnNotNegotiated` and
`DriverGone` are the tokio-only variants: `SpawnNotNegotiated` for an
erpc entry point invoked before `DFLAG_SPAWN` negotiation, `DriverGone`
for async driver-task exit.

`From<DriveError<A::Error>> for PgClientError` maps the five `DriveError`
variants to `RpcTimeout`, `NodeDown`, `Adapter`, `DriverGone`, and
`SpawnNotNegotiated`.
`From<PgError> for PgClientError` lifts the three codec variants verbatim.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `default_scope`, `LeaveOutcome`, `PgError`, `TermDescription`
  (from `erly-pg`).
- `AsyncAdapter`, `DFlags`, `HandshakeIdentity`, `HandshakeRole`,
  `PeerInfo` (from `erly-erldist`) -- `AsyncAdapter` is the bound on the
  client's own generic parameter, so a caller who cannot spell it cannot
  write the client type down at all; the rest is the handshake vocabulary
  `connect` takes.
- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the
  `with_adapter` argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

See `docs/crates/erly-pg.md` *Out of scope*; all out-of-domain entries
there apply here. This tokio client does not add new verbs beyond the
codec's five.

### Out of domain

- **Blocking I/O.** Handled by the sibling crate `erly-pg-blocking`.
  This crate is tokio-only.
- **Sans-io codec.** Wire encoders, decoders, and typed reply shapes live
  in `erly-pg`. ADR 0017 split that surface out so the sans-io property
  is preserved by construction.
- **Subscriptions.** `monitor_scope`, `monitor`, and `demonitor` bind
  the subscription to the calling BEAM process and its mailbox. The
  short-lived remote worker used by `rpc:call` exits after the initial
  snapshot, causing OTP to remove the subscription. Supporting this
  surface requires a dedicated long-lived peer bridge and event
  stream, not async wrappers around this point-query client.
- **Node-bound construction.** Per ADR 0025, the Node-bound entry point
  lives on `erly-node-tokio` (layer 7), not on this layer-5 client. The
  layer rule enforces the separation: this crate cannot depend on
  `erly-node-tokio`. The Node method is shipped.
- **Connection pooling.** Out of domain; compose with
  `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Wire-format hardening / DoS resistance.** Per the trust model:
  this crate trusts its peer is cookie-authenticated.

### Deferred (with engineering reason)

- **Differential oracle against OTP.** ADR 0016 carve-out: `erly-pg-tokio`
  is an adapter crate that threads `AsyncClient` RPC over the `erly-pg`
  codec without reinterpreting the wire format. Wire-format correctness
  is pinned by `erly-pg`'s own tests, validated end-to-end via
  `erly-pg-blocking`'s `tests/realotp.rs`. No committed oracle file is
  needed at this tier.
- **`tests/realotp.rs`.** Same engineering reason as the oracle entry
  above: this crate is an ADR-0016 adapter over the `erly-pg` codec,
  so a parallel async harness test would exercise identical wire shapes
  to the blocking sibling's `tests/realotp.rs` without surfacing
  different-runtime failure modes. The async-specific failure paths
  (`NodeDown` on adapter send error, `DriverGone` on driver exit) are
  covered by `tests/reply_unwrapping.rs` against `MockAsyncAdapter`.
  Lands when the async drive loop grows behaviour (timer cancellation,
  multi-call interleaving) that the mock cannot exercise faithfully.

## Definition of done for v0.1

- [x] `PgClient::connect` and `with_adapter` constructors present.
  `connect` performs EPMD lookup + dist handshake + local-caller synthesis
  via `erly-erldist-tokio` per ADR 0022.
- [x] `which_groups`, `get_members`, and `get_local_members` methods
  implemented: encode via codec, drive via `AsyncClient::run_rpc`, decode
  via codec, propagate errors via `From` impls.
- [x] `PgClientError` -- ten variants including `SpawnNotNegotiated` and
  `DriverGone`; implements `From<DriveError<A::Error>>` and
  `From<PgError>`; lifts `BadRpc` top-level from codec.
- [x] `tests/reply_unwrapping.rs` -- 16 async tests: happy-path
  drive-loop sanity for all five BIFs (empty + non-empty replies;
  join `ok`, leave `ok`->Left / `not_joined`->NotJoined),
  malformed-reply paths (`UnexpectedReply`, `DecodeMember`), adapter
  send-error path (`NodeDown` in async tier), `BadRpc` surface,
  live timeout path (`RpcTimeout`), and `NodeDown` display assertion.
- [x] `src/error.rs` inline tests (10) -- `From` impl round-trips,
  display assertions, `Connect` error propagation.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] All five workspace gates green.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-pg` (format-crate tier) and from
`erly-erldist-tokio` (authenticated-peer tier for the connection).
The tokio client trusts the remote node is one the caller chose to
connect to. Decode errors surface as typed values; no panics on
malformed replies. Same-access caveat: a user attacking their own
toolchain is out of scope.

## Performance budget

Same workload as `erly-pg` and `erly-pg-blocking`. The tokio layer
adds async overhead per call that is negligible compared to the network
round trip. The async driver task is spawned once at `connect` and held
for the lifetime of the client. Benchmarks deferred-with-trigger per
ADR 0015: trigger is a workload that issues thousands of `pg` queries
per second.

## Test strategy

**`tests/reply_unwrapping.rs`** (`MockAsyncAdapter`). Happy-path
drive-loop sanity tests for each of the five BIFs via `MockAsyncAdapter`:
empty and non-empty replies for `which_groups`, `get_members`, and
`get_local_members`; the `ok` reply for `join`; and the `ok`/`not_joined`
replies for `leave` (mapping to `LeaveOutcome::{Left, NotJoined}`). Also
covers the critical async-specific failure paths:

- Adapter send error surfaces as `NodeDown` (the async tier drains wakers
  on send failure; see *Notes on design choices*).
- No reply before the configured deadline surfaces as `RpcTimeout`.
- Malformed reply to `which_groups` surfaces as `UnexpectedReply`.
- Non-pid element in member list surfaces as `DecodeMember`.
- `{badrpc, Reason}` reply surfaces as `BadRpc`.

**`src/error.rs` inline tests (10).** Unit-level coverage of `From` impl
round-trips (`DriveError::Timeout -> RpcTimeout`, `DriveError::NodeDown
-> NodeDown`, `PgError::BadRpc -> BadRpc`, `PgError::UnexpectedReply ->
UnexpectedReply`), display assertions, and `Connect` error propagation.

**Oracle posture.** ADR 0016 carve-out: this crate is an adapter over
the `erly-pg` codec's encode/decode surface. The codec's correctness is
pinned by `erly-pg-blocking`'s `tests/realotp.rs` against a real OTP
node. No committed oracle file is needed at this tier.

**Test gap: real-BEAM async integration.** The blocking sibling's
`tests/realotp.rs` covers all five BIFs round-trip against a real BEAM.
Adding a parallel `erly-pg-tokio` async integration test is deferred
per the ADR-0016 adapter reasoning in *Deferred* above; lands when the
async drive loop grows behaviour the mock cannot exercise faithfully.

## Runtime stance

Tokio async. `PgClient::connect` spawns an `AsyncClient<A, _>` driver
task at construction time. Each BIF method awaits `AsyncClient::run_rpc`
through the spawned task's channel. `close()` gracefully shuts down the
driver task via `AsyncClient::shutdown`. No blocking std I/O; no sync
primitives. Cancellation-state-safe: dropping a future in flight leaves
the driver task consistent (per `erly-rpc-tokio`'s contract); the dropped
call's reply is discarded on the driver side.

## Open questions

None open.

## Notes on design choices

**`NodeDown` on async adapter send failure.** In the blocking client, an
adapter send error surfaces as `PgClientError::Adapter` (the typed error
propagates up directly). In the async client, a send failure causes the
`AsyncClient` driver to drain all pending wakers with `Status::Unknown`,
which callers receive as `NodeDown`. This asymmetry is intentional: the
async driver task cannot propagate a typed per-caller send error through
the channel; it signals channel-closed instead. The
`tests/reply_unwrapping.rs` test `adapter_send_error_surfaces_as_node_down`
pins this behaviour. It is not a bug; the distinction from the blocking
sibling is documented here and in the test file.

**Async query methods take `&self`.** The blocking sibling owns its adapter
and RPC state directly, so each query takes `&mut self` while it drives the
round trip. This tokio client sends commands to a driver task, so concurrent
queries only need shared access to the command handle and take `&self`.
`set_rpc_timeout` still takes `&mut self` because it mirrors
`erly-rpc-tokio::AsyncClient` and the wider tokio client family.

**`close().await` returns `ShutdownResult`.** The blocking sibling's `close`
is immediate and returns `()`. This client owns a background driver task, so
shutdown awaits that task and reports whether it exited cleanly or panicked.
Callers that do not need that diagnostic can ignore the result.

**`DriverGone` is a tokio-only variant.** The blocking client has no
driver task; all I/O is synchronous and either succeeds or fails in the
call frame. The async `AsyncClient` spawns a background task; if that task
exits for any reason other than `NodeDown` or a timeout, outstanding calls
receive `DriveError::DriverGone`. Surfacing this as a distinct variant lets
callers distinguish "channel is down" from "our own driver crashed" for
retry logic.

**`SpawnNotNegotiated` is a tokio-only variant, but not an async-specific
fault.** It lives only on the tokio side because the blocking client never
reaches an erpc entry point, while `From<DriveError<E>>` here has to be
total. `DriveError::SpawnNotNegotiated`
fires when an erpc entry point (`erpc_call` / `erpc_cast`) is invoked
against an `Rpc` built with `spawn_negotiated = false`; erpc requires
`DFLAG_SPAWN` to have been negotiated at the dist handshake. It is a
distinct fault from `DriverGone` (a dead driver task) and must not be
folded into it -- doing so tells the caller to inspect a crashed task
when the actual fix is `Rpc::new(local, true)`.

**`PgClientError` re-uses the same variant names as `erly-pg-blocking`'s
`PgClientError`.** Both live in different crates so there is no ambiguity.
Callers upgrading from blocking to tokio replace the import path;
match arms and error-handling code are unchanged. The codec-side variants
(`BadRpc`, `UnexpectedReply`, `DecodeMember`) are re-listed directly rather
than carried in a `Codec(PgError)` wrapper, matching the blocking sibling's
shape and `From<PgError>` flattening convention.
