# erly-sys-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-sys`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`;
same-layer DAG over `erly-erldist-tokio` per ADR 0009)
Peer-OTP: 26.0+ (inherits from `erly-sys`)

## What this crate is

The async tokio client half of the ADR-0028/0029 capability triplet for
OTP's `sys` module. Resolves the "`erly-sys-tokio` does not exist" backlog
item: `erly-sys` previously shipped a sans-io codec plus a
`erly-sys-blocking` client but no async sibling, the lone gap in the
otherwise-complete codec + `-blocking` + `-tokio` family shape. Pairs with
the sans-io codec in `erly-sys`: the codec owns the wire shapes and decoders;
this crate owns the async connection-driving client.

A tool builder calls `SysTokioClient::connect(...).await` and gets typed
`sys` information back without hand-assembling RPC envelopes or per-reply
term decoding. Its methods cover the same BIF surfaces present in
`erly-sys-blocking`:

Introspection queries:
- `get_status(name)`: pid, callback module, sys-state, parent, and opaque
  `pdict` / `debug` / `misc` payloads as a [`SysStatus`].
- `get_status_many(names)`: sequential batched dispatch over owned names;
  per-entry errors isolated in the returned `Vec`.
- `get_state(name)`: the callback module's state as an opaque `Term`.
- `log(name, flag)`: debug-log control and event retrieval.
- `trace(name, flag)` / `trace_with_timeout(name, flag, timeout)`:
  toggle event printing with the default or explicit timeout.
- `get_log(debug)`: extract events from `SysStatus::debug`.
- `statistics(name, flag)`: debug-statistics control and retrieval.

Each process operation also has a `_with_timeout` companion. The
`SysTimeout` argument is OTP's peer-side system-message deadline;
`set_rpc_timeout` controls the separate async distribution round trip.

Destructive verbs:
- `suspend(name)` / `resume(name)`: process suspension and resumption.
- `terminate(name, reason)`: order the target process to exit.
- `no_debug(name)`: cancel all debugging for the target.
- `change_code(name, module, old_vsn, extra)`: hot-code-swap via
  `Module:system_code_change/4`.
- `remove(name, func_or_func_id)`: remove a previously-installed debug
  function by `FuncId`.

Caller profile: same as `erly-sys`: gen_server-state inspectors,
supervision-tree walkers, HCR safety auditors. The tokio client serves the
same caller profile as the blocking sibling in an async runtime context;
both clients are available per ADR 0029.

This crate is the tokio client half of the `erly-sys` capability triplet.
The sans-io codec is `erly-sys`; the blocking sibling client is
`erly-sys-blocking`. All three share the same wire shape and method names.

Reference: `docs/crates/erly-sys.md` (codec scope);
`lib/stdlib/src/sys.erl`.

See `docs/stewardship/capability-family-shape.md` for the cross-crate shape
conventions (entry points, BadRpc lifting, group-leader handling, test
strategy).

## Scope

### Crate-wide shape

One struct (`SysTokioClient<A: AsyncAdapter + Send + 'static>`), two
entry-point constructors, eleven async BIF-wrapper methods, two timeout
accessors, one peer accessor, one graceful shutdown method, one error type
(`SysTokioClientError`), and re-exports of the codec's public surface.

### Entry points

- **`SysTokioClient::connect(local, peer, cookie, options).await`**:
  standalone Mode-A caller per ADR 0022. Performs EPMD lookup + dist
  handshake via `erly-erldist-tokio`, fabricates the local caller identity
  from the `HandshakeIdentity`, spawns the inner `AsyncClient` driver task.
  Returns `SysTokioClient<DistConnection>`.
- **`SysTokioClient::with_adapter(adapter, rpc, peer_info)`**: generic over
  the adapter; ADR-0024 entry point for sharing an adapter across BIF
  families or wiring a non-default transport (TLS, bespoke). This is the
  production multi-family adapter-sharing constructor first; it also backs
  the `MockAsyncAdapter` lifecycle tests.
- **Node-bound construction** lives on the node crate per ADR 0025 (the
  layer rule prevents this crate at layer 5 from depending on
  `erly-node-tokio` at layer 7). Lands when the first node-hosted tokio
  caller materialises.

#### Timeout accessors

```text
// Per-client RPC timeout (default 5 s). Applies to every async BIF method.
pub fn rpc_timeout(&self) -> Duration;
pub fn set_rpc_timeout(&mut self, timeout: Duration);
```

These accessors mirror the blocking sibling's surface; per-call timeouts
surface as `SysTokioClientError::RpcTimeout` when exceeded.

### Async BIF methods

All eleven methods are `async fn`, taking `&self` (except `get_status_many`,
also `&self`). Each encodes via the codec's encoder, drives the round trip
via `AsyncClient::run_rpc`, and decodes the reply via the codec's decoder.
Return types mirror the blocking sibling:

- `get_status(&self, name: Term) -> Result<SysStatus, SysTokioClientError>`
- `get_status_many(&self, names: impl IntoIterator<Item = Term>) ->
  Vec<Result<SysStatus, SysTokioClientError>>`
- `get_state(&self, name: Term) -> Result<Term, SysTokioClientError>`
- `log(&self, name: Term, flag: LogFlag) -> Result<LogReply, SysTokioClientError>`
- `statistics(&self, name: Term, flag: StatisticsFlag) -> Result<StatisticsReply, SysTokioClientError>`
- `suspend(&self, name: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)
- `resume(&self, name: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)
- `terminate(&self, name: Term, reason: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)
- `no_debug(&self, name: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)
- `change_code(&self, name: Term, module: Atom, old_vsn: Term, extra: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)
- `remove(&self, name: Term, func_or_func_id: Term) -> Result<(), SysTokioClientError>` (**DESTRUCTIVE**)

`name` is an arbitrary `Term` per the OTP `sys:name()` type; use
`erly_sys::name_local` or `erly_sys::name_pid` for the two most common forms.
`flag` arguments use the codec's typed `LogFlag` and `StatisticsFlag` enums.

### Error type

`SysTokioClientError` mirrors `SysClientError` from the blocking sibling,
replacing `DistBlockingError` with `DistTokioError`, adding `DriverGone`
for async-specific driver failure, and adding `SpawnNotNegotiated` for the
spawn-negotiation gate surfaced through the async drive loop. Thirteen
variants:

```text
pub enum SysTokioClientError {
    Connect(DistTokioError),
    Adapter(Box<dyn Error + Send + Sync>),
    BadRpc               { call: &'static str, reason: Box<Term> },
    UnexpectedReply      { call: &'static str, term: Box<Term> },
    DecodeStatus         { call: &'static str, got: TermDescription },
    DecodeStatistics     { call: &'static str, got: TermDescription },
    MissingStatisticsKey { call: &'static str, key: &'static str },
    ChangeCodeFailed     { call: &'static str, reason: Box<Term> },
    SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated),
    RpcTimeout           { call: &'static str },
    NodeDown             { call: &'static str, reason: ClosedReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone           { call: &'static str },
}
```

`Connect`: dist handshake failed.
`Adapter`: mid-call control-plane failure from the underlying `AsyncAdapter`.
`BadRpc`: the remote node returned a `{badrpc, Reason}` envelope. Lifted
top-level from `SysError::BadRpc` for caller-uniform retry logic across the
`-tokio` family per `docs/stewardship/capability-family-shape.md`.
`get_state` is the exception: OTP permits that exact tuple as callback
state, so its lossless decoder returns the tuple instead of lifting it.
`UnexpectedReply`: the remote returned a well-formed term whose shape does
not match the codec's typed reply expectation for the named call. Carries
the raw `Term` for diagnostic.
`DecodeStatus`: the `get_status` items list had an unexpected shape. Carries
the `TermDescription` from `erly-etf`.
`DecodeStatistics`: the `statistics` proplist had an unexpected shape.
`MissingStatisticsKey`: the `statistics` proplist was missing a required key.
`ChangeCodeFailed`: `change_code` returned a documented `{error, Reason}`.
`SpawnNotNegotiated`: an erpc entry point was invoked against an `Rpc`
built with `spawn_negotiated = false`. erpc requires `DFLAG_SPAWN` to
have been negotiated at the dist handshake; construct the `Rpc` via
`Rpc::new(local, true)` only when the adapter's `negotiated_flags()`
contains `DFlag::Spawn`.
`RpcTimeout`: round-trip exceeded the per-call timeout (default 5 s).
`NodeDown`: dist channel closed before reply arrived, or adapter send error
drained wakers (see *Notes on design choices*).
`ZeroCreation`: the supplied `HandshakeIdentity` carried `creation == 0`
per ADR 0012.
`DriverGone`: the async driver task exited unexpectedly while a call was in
flight. Not present in the blocking sibling's error type.

`TermDescription` is re-exported at the crate root (via `error.rs`) so
callers pattern-matching `DecodeStatus` / `DecodeStatistics` can name the
type without adding `erly-etf` as a direct dep.

`From<DriveError<A::Error>>` and `From<SysError>` are both implemented.
`BadRpc` is lifted top-level by the `From<SysError>` impl; all other codec
variants pass through to their matching client variants. Explicit `match`
arm (not `#[from]`) per the family convention.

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
- `ConnectOptions`, `DistTokioError` (from `erly-erldist-tokio`) --
  `DistTokioError` is the `Connect` error payload; `ConnectOptions` is a
  `connect` argument.
- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `Atom`, `NodeName` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

### Out of domain

- **Blocking I/O.** Handled by the sibling crate `erly-sys-blocking`. This
  crate is tokio-only.
- **Sans-io codec.** Encoders, decoders, typed reply shapes, and the codec
  error type live in `erly-sys`. Adding any of those here would re-introduce
  the conflation ADR 0017 split apart.
- **Connection pooling.** Out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Wire-format hardening / DoS resistance.** Per the trust model: this
  crate trusts its peer is cookie-authenticated.

### Deferred (with engineering reason)

- **Differential oracle against OTP.** ADR 0016 carve-out: `erly-sys-tokio`
  is an adapter crate that threads `AsyncClient` RPC over the `erly-sys`
  codec without reinterpreting the wire format. Wire-format correctness is
  pinned by `erly-sys`'s committed oracle. No duplicate oracle file is
  needed at this adapter tier.
- **Node-bound construction.** Per ADR 0025, the entry point lives on
  `erly-node-tokio::Node` as `Node::start_sys_tokio`; it is shipped.

### Deferred (inherited from the codec, with engineering reason)

- **`sys:replace_state/2,3` and `sys:install/2,3`.** Both take a `dbg_fun()`
  / `StateFun` closure argument that a Rust caller cannot construct to cross
  the dist wire. See `docs/crates/erly-sys.md`'s *Deferred* section for the
  full reasoning and OTP source citations; this wrapper inherits the codec's
  deferral (there is nothing for this crate to wrap until the codec ships an
  encoder/decoder pair). Same posture as `erly-sys-blocking`.

## Definition of done for v0.1

- [x] `SysTokioClient::connect`, `with_adapter` present; `connect` performs
  local-caller validation before network I/O, then the dist handshake via
  `erly-erldist-tokio` per ADR 0022.
- [x] All eleven async BIF methods implemented: `get_status`,
  `get_status_many`, `get_state`, `log`, `statistics`, `suspend`, `resume`,
  `terminate`, `no_debug`, `change_code`, `remove`.
- [x] Destructive verbs have doc-comments marking them destructive.
- [x] `SysTokioClientError` implements `From<DriveError<A::Error>>` and
  `From<SysError>`; lifts `BadRpc` top-level; adds `Connect`, `Adapter`,
  `RpcTimeout`, `NodeDown`, `ZeroCreation`, `DriverGone`,
  `SpawnNotNegotiated`; re-exports `TermDescription`.
- [x] `tests/reply_unwrapping.rs` (30 async tests): happy-path drive-loop
  sanity tests for each BIF (both `LogReply` variants, all three
  `StatisticsReply` variants), malformed reply paths, destructive-verb
  happy/error paths, `BadRpc` detection, adapter send error (`NodeDown`),
  `RpcTimeout`, and `get_status_many` per-entry error isolation.
- [x] `tests/lifecycle.rs` -- sequential ordering, decode-error recovery,
  and graceful driver shutdown without an RPC.
- [x] `tests/zero_creation.rs` -- invalid local identity fails before
  network I/O.
- [x] `tests/realotp.rs` -- async `get_status`, `get_state`, `log`, and
  `statistics` round trips against pinned OTP.
- [x] `src/error.rs` inline tests (14): `From` impl round-trips, display
  assertions, and timeout / node-down / adapter / connect variant checks.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-sys-tokio --all-targets` passes.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-sys` (format-crate tier: decode errors surface as typed
values, not panics) and from `erly-erldist-tokio` (authenticated-peer tier
for the connection). The tokio client trusts the remote node is one the
caller chose to connect to. Same-access caveat: a user attacking their own
toolchain is out of scope.

This crate ships the same peer-side-mutating verbs as the blocking sibling
(`suspend` / `resume` / `terminate` / `no_debug` / `change_code` / `remove`,
and the `On` / `Off` / `OnLast` / `Print` flag arms of `log` /
`statistics`), all of which change peer-side state with no built-in
dead-man's-switch. A caller that leaves a target suspended, or leaves debug
flags enabled and then disconnects, leaves the peer in that state.
`terminate` is fire-and-forget (asynchronous by OTP design). Compose with
`erly-anchor`'s linked-anchor pattern to roll back the mutation on
disconnect where recovery is meaningful.

## Performance budget

Same workload as `erly-sys` and `erly-sys-blocking`. The tokio layer adds
one round-trip latency per call (5-second default timeout); the async
runtime overhead is negligible compared to the network cost. No caching;
stateless per-call. The async driver task is spawned once at `connect` and
held for the lifetime of the client. No benchmark gate at v0.1 (per
ADR 0015, a measurement gate waits for a caller that surfaces a
perf-sensitive workload).

## Test strategy

**`tests/reply_unwrapping.rs`** (`MockAsyncAdapter`, 30 async tests).
Happy-path drive-loop sanity tests for each of the eleven BIFs via
`MockAsyncAdapter`. Mirrors the blocking sibling's `tests/reply_unwrapping.rs`
with async shapes. Also covers:

- Both `LogReply` variants (`Ok`, `Events(_)`) and all three
  `StatisticsReply` variants (`Ok`, `NoStatistics`, `Stats(_)`).
- Malformed reply paths for each BIF surface as `UnexpectedReply`,
  `DecodeStatus`, or `MissingStatisticsKey`.
- Destructive-verb happy paths and `change_code` `{error, Reason}` ->
  `ChangeCodeFailed`.
- `BadRpc` detection via `suspend` and `get_status_many`.
- Adapter send error surfaces as `NodeDown` (async-specific path; see
  *Notes on design choices*).
- `RpcTimeout` on no-reply with a short per-call timeout.

**`src/error.rs` inline tests (14).** Unit-level coverage of `From` impl
round-trips (`DriveError::Timeout -> RpcTimeout`, `DriveError::NodeDown ->
NodeDown`, `DriveError::SpawnNotNegotiated -> SpawnNotNegotiated`), display
assertions, `From<SysError>` flattening of every codec variant,
`From<SpawnNotNegotiated>`, and `Connect` error propagation.

**`tests/lifecycle.rs`.** Verifies that sequential calls share one driver
and preserve request order, a decode failure does not poison the next
request, and graceful close sends no RPC.

**`tests/zero_creation.rs`.** Verifies that an invalid local identity
returns `ZeroCreation` before EPMD lookup or dist connection.

**`tests/realotp.rs`.** Drives `get_status`, lossless badrpc-shaped
`get_state`, `log`, and `statistics` through the Tokio dist adapter against
the mise-pinned OTP, then verifies graceful shutdown.

**Oracle posture.** ADR 0016 carve-out: this crate is an adapter over the
`erly-sys` codec's encode/decode surface. The codec's committed oracle
covers the wire-format boundary. No duplicate oracle file is needed at
this tier.

## Runtime stance

Tokio async. `SysTokioClient::connect` spawns an `AsyncClient<A, _>` driver
task at construction time. Each BIF method call awaits `AsyncClient::run_rpc`
through the spawned task's channel. `close()` gracefully shuts down the
driver task via `AsyncClient::shutdown`. No blocking std I/O; no sync
primitives. Cancellation-state-safe: dropping a future in flight leaves the
driver task consistent (per `erly-rpc-tokio`'s contract); the dropped call's
reply is discarded on the driver side.

## Open questions

1. **Connection re-use across multiple `-tokio` families.** A tool builder
   driving cluster-style queries across multiple BIF families currently
   builds one client per family. A shared-connection abstraction is
   speculative ergonomics: no caller has surfaced multi-wrapper composition.
   Waits for a caller per `simplicity.md`.
2. **Process-walk composition.** Given a `which_children` result from
   `erly-supervisor-tokio`, walking each child pid through
   `SysTokioClient::get_status` is a natural composition. A helper that takes
   `&[Pid]` and returns `Vec<SysStatus>` would amortise some setup cost.
   Earns its place when a cluster-explorer or HCR-safety caller surfaces a
   concrete walk need.

## Notes on design choices

**`NodeDown` on async adapter send failure.** In the blocking client, an
adapter send error surfaces as `SysClientError::Adapter` (the typed error
propagates up directly). In the async client, a send failure causes the
`AsyncClient` driver to drain all pending wakers with `Status::Unknown`,
which callers receive as `NodeDown`. This asymmetry is intentional: the
async driver task cannot propagate a typed per-caller send error through the
channel; it signals channel-closed instead. The
`tests/reply_unwrapping.rs::adapter_send_error_surfaces_as_node_down` test
pins this behaviour. It is not a bug; the distinction from the blocking
sibling is documented here and in the test file.

**`DriverGone` is a tokio-only variant.** The blocking client has no driver
task; all I/O is synchronous and either succeeds or fails in the call frame.
The async `AsyncClient` spawns a background task; if that task panics or
exits for any reason other than `NodeDown` or a timeout, outstanding calls
receive `DriveError::DriverGone`. Surfacing this as a distinct variant lets
callers distinguish "channel is down" from "our own driver crashed" for
retry logic.

**`BadRpc` is lifted top-level.** `From<SysError>` lifts `BadRpc` out of the
codec's error space and into the client's top-level enum. The remaining
codec variants pass through to their matching client variants. `#[from]` is
not used because it cannot lift a single variant selectively; the explicit
`match` impl is canonical for this family per
`docs/stewardship/capability-family-shape.md`.

## Cross-references

Foundation primitives this tokio client composes with:

- **AsyncAdapter trait.** Canonical at `erly-erldist` (sans-io tier, next to
  `DistMessage` / `DistEvent`); concrete impl in
  `erly-erldist-tokio::DistConnection`. `SysTokioClient` is generic over the
  trait, so TLS or other transports work without code change at the call
  site.
- **Multi-peer.** Drive multiple `SysTokioClient` instances from a
  `erly-dist-pool-tokio::Pool` for cluster-wide gen_server-state snapshots.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "snapshot `code_server`'s state on every cluster
  member at once."
- **Blocking sibling.** `erly-sys-blocking` for the same BIF surface over a
  blocking adapter. Both clients expose the same method names and return the
  same codec types (`SysStatus`, `Statistics`, etc.).
