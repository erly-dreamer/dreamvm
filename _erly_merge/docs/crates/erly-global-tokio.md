# erly-global-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-global`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`)
Peer-OTP: 26.0+ (inherits from `erly-global`)

## What this crate is

The async tokio client half of the ADR-0029 capability triplet for OTP's
`global` name-registration module. Pairs with the sans-io codec in
`erly-global`: the codec owns the wire encoders, decoders, and typed
reply shapes; this crate owns the async connection-driving client.

A tool builder calls `GlobalClient::connect(...).await` and gets typed
`global` results back without hand-assembling RPC envelopes or
per-reply term decoding.

The client exposes the codec's RPC-capable BIF surface:

- `registered_names()` -- list of all globally-registered names in the
  cluster. Names are arbitrary `Term` values per OTP (`Name :: term()`).
- `whereis_name(name)` -- `Ok(Some(pid))` when the name is registered,
  `Ok(None)` for `undefined`, typed error for unexpected shapes.
- `register_name(name, pid)` -- associates a name with a pid
  cluster-wide; `Ok(true)` (`yes`) or `Ok(false)` (`no`).
- `unregister_name(name)` -- removes a name; always `Ok(())` (`ok`).
- `re_register_name(name, pid)` -- atomically re-associates a name;
  always `Ok(())` (`yes`).
- `set_lock(id)` / `set_lock_nodes(id, nodes)` -- acquires a
  cluster-wide lock identified by `LockId`; `Ok(bool)`.
- `set_lock_retries(id, nodes, retries)` -- acquires with an immediate,
  bounded, or infinite `LockRetries` policy; `Ok(bool)`.
- `del_lock(id)` / `del_lock_nodes(id, nodes)` -- releases the lock;
  always `Ok(())` (`true`).
- `sync()` / `sync_nodes(nodes)` -- synchronizes global state with
  every connected node or an explicit subset; `{error, Reason}`
  surfaces as `GlobalClientError::SyncFailed`.
- `disconnect()` -- disconnects every node known to the peer's global
  name server and returns the disconnected node names.
- `info()` -- returns OTP's undocumented private state record as an
  opaque `Term`.

Caller profile: same as `erly-global` -- cluster topology tools,
name-registry dashboards, distributed debugging aids, cluster-wide
mutual exclusion. The tokio client serves the same caller profile as
`erly-global-blocking` but in an async runtime context; both clients
are available per ADR 0029.

This crate is the tokio client half of the `erly-global` capability
triplet. The sans-io codec is `erly-global`; the blocking sibling client
is `erly-global-blocking`. All three share the same wire shape and method
names.

Reference: `lib/kernel/src/global.erl`.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, test strategy).

## Scope

### Crate-wide shape

One struct (`GlobalClient<A: AsyncAdapter + Send + 'static>`), two
entry-point constructors, async BIF-wrapper methods, two timeout
accessors, one peer accessor, one graceful shutdown method, one
re-exported argument types (`LockId`, `LockRetries`), and one error type
(`GlobalClientError`).

### Entry points

- **`GlobalClient::connect(local, peer, cookie, options).await`** --
  standalone Mode-A caller per ADR 0022. Performs EPMD lookup + dist
  handshake via `erly-erldist-tokio`, fabricates the local caller
  identity from the `HandshakeIdentity`, spawns the inner `AsyncClient`
  driver task. Returns `GlobalClient<DistConnection>`.
- **`GlobalClient::with_adapter(adapter, rpc, peer_info)`** -- generic
  over the adapter; ADR-0024 entry point for sharing an adapter across
  BIF families or wiring a non-default transport (TLS, bespoke). Also
  backs the `MockAsyncAdapter` lifecycle tests.
- **`rpc_timeout() -> Duration` / `set_rpc_timeout(Duration)`** -- per-client
  RPC timeout (default 5 s). Applies to every async BIF method.
- **Node-bound construction** lives on the node crate per ADR 0025
  (the layer rule prevents this crate at layer 5 from depending on
  `erly-node-tokio` at layer 7). The shipped entry point is
  `erly_node_tokio::Node::start_global_tokio`.

### Async BIF methods

All methods are `async fn`, taking `&self`. Each encodes via the
codec's encoder, drives the round trip via `AsyncClient::run_rpc`,
and decodes the reply via the codec's decoder:

- `registered_names(&self) -> Result<Vec<Term>, GlobalClientError>`
- `whereis_name(&self, name: Term) -> Result<Option<Pid>, GlobalClientError>`
- `register_name(&self, name: Term, pid: Pid) -> Result<bool, GlobalClientError>`
- `unregister_name(&self, name: Term) -> Result<(), GlobalClientError>`
- `re_register_name(&self, name: Term, pid: Pid) -> Result<(), GlobalClientError>`
- `set_lock(&self, id: LockId) -> Result<bool, GlobalClientError>`
- `set_lock_nodes(&self, id: LockId, nodes: Vec<NodeName>) -> Result<bool, GlobalClientError>`
- `set_lock_retries(&self, id: LockId, nodes: Vec<NodeName>, retries: LockRetries) -> Result<bool, GlobalClientError>`
- `del_lock(&self, id: LockId) -> Result<(), GlobalClientError>`
- `del_lock_nodes(&self, id: LockId, nodes: Vec<NodeName>) -> Result<(), GlobalClientError>`
- `sync(&self) -> Result<(), GlobalClientError>`
- `sync_nodes(&self, nodes: Vec<NodeName>) -> Result<(), GlobalClientError>`
- `disconnect(&self) -> Result<Vec<NodeName>, GlobalClientError>`
- `info(&self) -> Result<Term, GlobalClientError>`

`set_lock` / `set_lock_nodes` can await indefinitely against a
contested lock: both arities default `Retries` to `infinity` on the
OTP side and can hit `set_rpc_timeout`. `set_lock_retries` accepts
`LockRetries::Finite(0)` for one immediate attempt, a positive finite
retry bound, or `LockRetries::Infinity`.

### Error type

`GlobalClientError` mirrors `GlobalClientError` from the blocking
sibling, replacing `DistBlockingError` with `DistTokioError` and adding
two variants: `SpawnNotNegotiated` for an erpc call made without a
negotiated spawn flag, and `DriverGone` for async driver-task failure.
Ten variants:

- `Connect(DistTokioError)` -- dist handshake failed.
- `Adapter(Box<dyn Error + Send + Sync>)` -- mid-call control-plane
  failure from the underlying `AsyncAdapter`.
- `BadRpc { call, reason: Box<Term> }` -- the remote node returned a
  `{badrpc, Reason}` envelope. Lifted top-level from
  `GlobalError::BadRpc` per the capability-family-shape convention.
- `SyncFailed { call, reason: Box<Term> }` -- `global:sync/0,1`
  returned `{error, Reason}`. Lifted from `GlobalError::SyncFailed`.
- `UnexpectedReply { call, term: Box<Term> }` -- reply was neither a
  list (for `registered_names`) nor a `pid()` / `undefined` (for
  `whereis_name`). Lifted from `GlobalError::UnexpectedReply`.
- `SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated)` -- an erpc entry
  point was invoked against an `Rpc` built with `spawn_negotiated =
  false`. erpc requires `DFLAG_SPAWN` to have been negotiated at the
  dist handshake; construct the `Rpc` via `Rpc::new(local, true)` only
  when the adapter's `negotiated_flags()` contains `DFlag::Spawn`.
- `RpcTimeout { call }` -- round-trip exceeded the per-call timeout
  (default 5s).
- `NodeDown { call, reason: ClosedReason }` -- dist channel closed before
  reply arrived, or adapter send error drained wakers; carries the close
  reason captured by the async drive loop (see *Notes on design choices*).
- `ZeroCreation(erly_rpc::ZeroCreation)` -- the supplied
  `HandshakeIdentity` carried `creation == 0`, which is invalid per
  ADR 0012.
- `DriverGone { call }` -- the async driver task exited unexpectedly
  while a call was in flight. Not present in the blocking sibling's
  error type.

`From<DriveError<A::Error>>` and `From<GlobalError>` are both
implemented; `BadRpc`, `SyncFailed`, and `UnexpectedReply` are lifted top-level by
the `From<GlobalError>` impl.

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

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
- `Rpc`, `ZeroCreation` (from `erly-rpc`) -- `Rpc` is the `with_adapter`
  argument; `ZeroCreation` is an error-variant payload.
- `NodeName`, `Pid` (from `erly-symbols`) -- the identity types this
  crate's public signatures take and return.

## Out of scope

See `docs/crates/erly-global.md` *Out of scope*; the codec's
out-of-domain entries (`register_name/3` / `re_register_name/3`
explicit-resolver forms, `register_name_external` /
`unregister_name_external`, `trans/2,3,4`, `send/2`, global server
lifecycle, conflict-resolution callbacks,
`global_group`/`global_search`) apply equally here. The tokio
client does not add verbs beyond the codec.

### Out of domain

- **Blocking I/O.** Handled by the sibling crate `erly-global-blocking`.
  This crate is tokio-only.
- **Connection pooling.** Out of domain; compose with
  `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Node-bound construction.** Per ADR 0025 and the layer rule, the
  Node-hosted entry point lives on `erly-node-tokio` (layer 7), not
  here (layer 5). This crate provides the standalone constructors;
  the Node-bound shape is available as
  `erly_node_tokio::Node::start_global_tokio`.

### Deferred (with engineering reason)

- **Differential oracle against OTP.** ADR 0016 carve-out:
  `erly-global-tokio` is an adapter crate that threads `AsyncClient`
  RPC over the `erly-global` codec without reinterpreting the wire
  format. Wire-format correctness is pinned by the codec's encode/decode
  surface, end-to-end verified by `erly-global-blocking`'s
  `tests/realotp.rs`. No committed oracle file is needed at this tier.
- **`tests/realotp.rs`.** Same engineering reason as the oracle entry
  above: this crate is an ADR-0016 adapter over the `erly-global`
  codec, so a parallel async harness test would exercise identical wire
  shapes to the blocking sibling's `tests/realotp.rs` without surfacing
  different-runtime failure modes. The async-specific failure paths
  (`NodeDown` on adapter send error, `DriverGone` on driver exit) are
  covered by `tests/reply_unwrapping.rs` against `MockAsyncAdapter`.
  Lands when the async drive loop grows behaviour (timer cancellation,
  multi-call interleaving) that the mock cannot exercise faithfully.

## Definition of done for v0.1

- [x] `GlobalClient::connect` and `with_adapter` present; `connect`
  performs dist handshake + local-caller synthesis via
  `erly-erldist-tokio` per ADR 0022.
- [x] All methods (`registered_names`, `whereis_name`,
  `register_name`, `unregister_name`, `re_register_name`,
  `set_lock`, `set_lock_nodes`, `set_lock_retries`, `del_lock`,
  `del_lock_nodes`, `sync`, `sync_nodes`, `disconnect`, `info`)
  implemented and tested.
- [x] `GlobalClientError` implements `From<DriveError<A::Error>>` and
  `From<GlobalError>`; lifts `BadRpc`, `SyncFailed`, and
  `UnexpectedReply` top-level;
  adds `Connect`, `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`,
  `SpawnNotNegotiated`, `DriverGone`.
- [x] `tests/reply_unwrapping.rs` contains async tests
  covering happy-path drive-loop sanity per BIF (query and mutation),
  `undefined`-atom `whereis_name` (`Ok(None)`), tuple name argument,
  malformed reply paths (`UnexpectedReply` for non-list,
  non-pid/undefined, other-atom cases per BIF, and invalid disconnect
  nodes), synchronization errors, opaque info terms, adapter send error
  (`NodeDown`), `BadRpc` detection, and `NodeDown` display assertion.
- [x] `src/error.rs` inline tests cover `From` impl round-trips
  (`DriveError::Timeout -> RpcTimeout`, `DriveError::NodeDown ->
  NodeDown`, `GlobalError::BadRpc -> BadRpc`, `GlobalError::SyncFailed
  -> SyncFailed`, `GlobalError::UnexpectedReply -> UnexpectedReply`),
  display assertions, and `Connect` error
  propagation.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-global-tokio --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-global` (format-crate tier) and from
`erly-erldist-tokio` (authenticated-peer tier for the connection).
The tokio client trusts the remote node is one the caller chose to
connect to. Decode errors surface as typed values; no panics on
malformed replies.

Same-access caveat: a user attacking their own toolchain is out of scope.

## Performance budget

Same workload as `erly-global` and `erly-global-blocking`. The tokio
layer adds one round-trip latency per call (5-second default timeout);
the async runtime overhead is negligible compared to the network cost.
No caching; stateless per-call. The async driver task is spawned once
at `connect` and held for the lifetime of the client. Benchmarks
deferred-with-trigger per ADR 0015.

## Test strategy

**`tests/reply_unwrapping.rs`** (`MockAsyncAdapter`).
Happy-path drive-loop sanity tests for each BIF (query and mutation)
via `MockAsyncAdapter`. Mirrors the blocking sibling's
`tests/reply_unwrapping.rs` with async shapes. Also covers the
critical async-specific failure paths:

- Adapter send error surfaces as `NodeDown` (the async tier drains
  wakers on send failure; see *Notes on design choices*).
- `BadRpc` surfaces when OTP wraps the reply in `{badrpc, Reason}`.
- `whereis_name` with `undefined` returns `Ok(None)`.
- `whereis_name` with a non-pid/non-undefined atom or integer surfaces
  as `UnexpectedReply`.
- Tuple names are passed and decoded verbatim.
- `register_name` `yes`/`no` -> `true`/`false`; `set_lock` `true`/`false`
  round-trip.
- `unregister_name` / `re_register_name` / `del_lock` malformed-atom
  paths surface as `UnexpectedReply`.
- `sync` / `sync_nodes`, `disconnect`, and `info` cover successful
  replies, explicit node options, synchronization failure, invalid
  disconnect nodes, and opaque state preservation.

**`src/error.rs` inline tests**. Unit-level coverage of
`From` impl round-trips (`DriveError::Timeout -> RpcTimeout`,
`DriveError::NodeDown -> NodeDown`, `GlobalError::BadRpc -> BadRpc`,
`GlobalError::UnexpectedReply -> UnexpectedReply`), display assertions,
and `Connect` error propagation.

**Oracle posture.** ADR 0016 carve-out: this crate is an adapter over
the `erly-global` codec's encode/decode surface. The codec's own
deferred oracle (integration-tested via `erly-global-blocking`'s
`tests/realotp.rs`) covers the wire-format boundary. No committed oracle
file is needed at this tier.

## Runtime stance

Tokio async. `GlobalClient::connect` spawns an `AsyncClient<A, _>`
driver task at construction time. Each BIF method call awaits
`AsyncClient::run_rpc` through the spawned task's channel. `close()`
gracefully shuts down the driver task via `AsyncClient::shutdown`.
No blocking std I/O; no sync primitives.

Cancellation-state-safe: dropping a future in flight leaves the driver
task consistent (per `erly-rpc-tokio`'s contract); the dropped call's
reply is discarded on the driver side.

## Open questions

1. **Connection re-use across multiple `XClient` families.** A tool
   builder driving cluster-style queries across multiple BIF families
   currently builds one `XClient` per family. A shared-connection
   abstraction earns its place when a caller surfaces multi-wrapper
   composition; not earned at v0.1.

## Notes on design choices

- **`NodeDown` on adapter send error.** In the async tier, when `send`
  fails the driver calls `drain_wakers_closed`, which fires
  `Status::Unknown` on all pending wakers before returning
  `StepResult::AdapterError`. The client receives `Status::Unknown` on
  the reply oneshot, which maps to `NodeDown`. The blocking sibling
  surfaces this differently; the comment in `tests/reply_unwrapping.rs`
  records the async-specific mapping.
- **`DriverGone` is a tokio-only variant.** The blocking sibling never
  spawns a driver task, so it has no equivalent variant. `DriverGone`
  fires when the inner `AsyncClient` driver task exits before the call
  completes -- e.g. the tokio runtime is dropped while a call is in
  flight.
- **Connection-owning, not borrowing.** Same call as the blocking
  sibling and the rest of the live-node family. v0.1 keeps the
  connection-owning shape for symmetry.
- **Error wrapping over flattening.** `GlobalClientError` mirrors the
  codec's `GlobalError` variants (`BadRpc`, `UnexpectedReply`) directly
  rather than carrying a `Codec(GlobalError)` wrapper.
  `From<GlobalError>` flattens at the boundary so call sites use `?`
  naturally. Matches the blocking sibling's convention.

## Cross-references

- **`erly-global`** -- the sans-io codec; scope doc is the authority on
  BIF coverage, wire shapes, name-term semantics, and out-of-domain
  entries.
- **`erly-global-blocking`** -- the blocking sibling; same BIF surface.
- **`erly-rpc-tokio`** -- the `AsyncClient` drive loop this crate
  wraps.
- **`erly-dist-pool-tokio`** -- compose for multi-peer fan-out.
- **`erly-erldist-tokio`** -- the default concrete `AsyncAdapter`
  implementation used by `GlobalClient::connect`.
