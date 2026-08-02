# erly-supervisor-tokio

Status: ready
Release: v0.1
Layer: 5 (depends on `erly-supervisor`, `erly-symbols`, `erly-etf`,
`erly-rpc`, `erly-rpc-tokio`, `erly-erldist`, `erly-erldist-tokio`;
same-layer DAG over `erly-erldist-tokio` per ADR 0009)
Peer-OTP: 26.0+ (inherits from `erly-supervisor`)
`stop/1,3` requires OTP 29+; older peers surface `BadRpc`.

## What this crate is

The async tokio client half of the ADR-0029 capability triplet for OTP's
`supervisor` module. Pairs with the sans-io codec in `erly-supervisor`:
the codec owns the wire shapes and decoders; this crate owns the async
connection-driving client.

A tool builder calls `SupervisorClient::connect(...).await` and gets typed
supervisor information back without hand-assembling RPC envelopes or
per-reply term decoding. Its methods mirror the blocking sibling:

Read-only:
- `which_children(sup_ref)`: list all children with current process state.
- `which_child(sup_ref, id)`: retrieve one child on OTP 28+.
- `check_childspecs(child_specs)`: validate child specifications.
- `check_childspecs_with_auto_shutdown(child_specs, mode)`: validate
  specifications for a typed `auto_shutdown` mode.
- `count_children(sup_ref)`: four-counter summary (`specs`, `active`,
  `supervisors`, `workers`).
- `get_childspec(sup_ref, id)`: retrieve a single child spec by id, or
  `None` when the id does not exist.
- `get_callback_module(pid)`: return the supervisor's callback module
  as a bare `Atom`.

Destructive:
- `restart_child(sup_ref, id)`: restart a stopped child.
- `terminate_child(sup_ref, id)`: terminate a running child.
- `delete_child(sup_ref, id)`: remove a child spec from the supervisor.
- `stop(sup_ref)`: synchronously stop a supervisor tree on OTP 29+.
- `stop_with_reason(sup_ref, reason, timeout)`: stop a supervisor tree
  with an explicit reason and typed finite or infinite timeout.
- `start_child(sup_ref, child_spec_or_args)`: dynamically start a new child.
- `start_child_typed(sup_ref, spec)`: dynamically start a child from
  the typed `ChildSpec` map builder.

Caller profile: same as `erly-supervisor`: deployment orchestration
tools, HCR safety auditors, supervision-tree walkers. The tokio client
serves the same caller profile as the blocking sibling in an async
runtime context; both clients are available per ADR 0029.

This crate is the tokio client half of the `erly-supervisor` capability
triplet. The sans-io codec is `erly-supervisor`; the blocking sibling
client is `erly-supervisor-blocking`. All three share the same wire shape
and method names.

Reference: `docs/crates/erly-supervisor.md` (codec scope);
`lib/stdlib/src/supervisor.erl`.

See `docs/stewardship/capability-family-shape.md` for the cross-crate
shape conventions (entry points, BadRpc lifting, group-leader handling,
test strategy).

## Scope

### Crate-wide shape

One struct (`SupervisorClient<A: AsyncAdapter + Send + 'static>`), two
entry-point constructors, nine async client methods over eight BIFs, two
timeout accessors, one peer accessor, one graceful shutdown method, one error type
(`SupervisorClientError`), and re-exports of the codec's public surface.

### Entry points

- **`SupervisorClient::connect(local, peer, cookie, options).await`**:
  standalone Mode-A caller per ADR 0022. Performs EPMD lookup + dist
  handshake via `erly-erldist-tokio`, fabricates the local caller identity
  from the `HandshakeIdentity`, spawns the inner `AsyncClient` driver task.
  Returns `SupervisorClient<DistConnection>`.
- **`SupervisorClient::with_adapter(adapter, rpc, peer_info)`**: generic
  over the adapter; ADR-0024 entry point for sharing an adapter across
  BIF families or wiring a non-default transport (TLS, bespoke). Also
  backs the `MockAsyncAdapter` lifecycle tests.
- **Node-bound construction** lives on the node crate per ADR 0025 (the
  layer rule prevents this crate at layer 5 from depending on
  `erly-node-tokio` at layer 7). Lands when the first node-hosted tokio
  caller materialises and `erly-node-tokio` reaches readiness.

#### Timeout accessors

```text
// Per-client RPC timeout (default 5 s). Applies to every async BIF method.
pub fn rpc_timeout(&self) -> Duration;
pub fn set_rpc_timeout(&mut self, timeout: Duration);
```

These accessors mirror the blocking sibling's surface; per-call timeouts
surface as `SupervisorClientError::RpcTimeout` when exceeded.

### Async BIF methods

All eight methods are `async fn`, taking `&self`. Each encodes via the
codec's encoder, drives the round trip via `AsyncClient::run_rpc`, and
decodes the reply via the codec's decoder. Return types mirror the blocking
sibling:

- `which_children(&self, sup_ref: Term) -> Result<Vec<ChildInfo>, SupervisorClientError>`
- `which_child(&self, sup_ref: Term, id: Term) -> Result<Option<ChildInfo>, SupervisorClientError>`
- `check_childspecs(&self, child_specs: Term) -> Result<ChildSpecValidation, SupervisorClientError>`
- `check_childspecs_with_auto_shutdown(&self, child_specs: Term, auto_shutdown: AutoShutdown) -> Result<ChildSpecValidation, SupervisorClientError>`
- `count_children(&self, sup_ref: Term) -> Result<ChildCounts, SupervisorClientError>`
- `get_childspec(&self, sup_ref: Term, id: Term) -> Result<Option<Term>, SupervisorClientError>`
- `get_callback_module(&self, pid: Pid) -> Result<Atom, SupervisorClientError>`
- `restart_child(&self, sup_ref: Term, id: Term) -> Result<RestartChildOk, SupervisorClientError>` (**DESTRUCTIVE**)
- `terminate_child(&self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError>` (**DESTRUCTIVE**)
- `delete_child(&self, sup_ref: Term, id: Term) -> Result<(), SupervisorClientError>` (**DESTRUCTIVE**)
- `stop(&self, sup_ref: Term) -> Result<(), SupervisorClientError>` (**DESTRUCTIVE**, OTP 29+)
- `stop_with_reason(&self, sup_ref: Term, reason: Term, timeout: SupervisorTimeout) -> Result<(), SupervisorClientError>` (**DESTRUCTIVE**, OTP 29+)
- `start_child(&self, sup_ref: Term, child_spec_or_args: Term) -> Result<StartChildResult, SupervisorClientError>` (**DESTRUCTIVE**)
- `start_child_typed(&self, sup_ref: Term, spec: &ChildSpec) -> Result<StartChildResult, SupervisorClientError>` (**DESTRUCTIVE**)

`start_child_typed` encodes the builder to OTP's canonical map form and
returns the same result variants as `start_child`. The raw method remains
available for legacy tuple-form specifications and `simple_one_for_one`
extra-argument lists.

`sup_ref` is an arbitrary `Term` encoding one of the five `sup_ref()` forms;
use `erly_supervisor::sup_local` or `erly_supervisor::sup_pid` for the two
most common forms.

### Error type

`SupervisorClientError` mirrors `SupervisorClientError` from the blocking
sibling, replacing `DistBlockingError` with `DistTokioError`, adding
`DriverGone` for async-specific driver failure, and adding
`SpawnNotNegotiated` for the spawn-negotiation gate surfaced through the
async drive loop. Thirteen variants:

```text
pub enum SupervisorClientError {
    Connect(DistTokioError),
    Adapter(Box<dyn Error + Send + Sync>),
    BadRpc              { call: &'static str, reason: Box<Term> },
    UnexpectedReply     { call: &'static str, term: Box<Term> },
    DecodeChild         { call: &'static str, got: TermDescription },
    MissingCountKey     { call: &'static str, key: &'static str },
    MalformedCountValue { call: &'static str, key: &'static str, got: TermDescription },
    SpawnNotNegotiated(erly_rpc::SpawnNotNegotiated),
    RpcTimeout          { call: &'static str },
    NodeDown            { call: &'static str, reason: ClosedReason },
    ChildMutationFailed { call: &'static str, reason: ChildMutationReason },
    ZeroCreation(erly_rpc::ZeroCreation),
    DriverGone          { call: &'static str },
}
```

`Connect`: dist handshake failed.
`Adapter`: mid-call control-plane failure from the underlying `AsyncAdapter`.
`BadRpc`: the remote node returned a `{badrpc, Reason}` envelope. Lifted
top-level from `SupervisorError::BadRpc` for caller-uniform retry logic
across the `-tokio` family per `docs/stewardship/capability-family-shape.md`.
`UnexpectedReply`: the remote returned a well-formed term whose shape
does not match the codec's typed reply expectation for the named call
(e.g. `which_children` returned a non-list reply). Carries the raw
`Term` for diagnostic without forcing the codec to enumerate every
malformation as a typed variant.
`DecodeChild`: a child entry inside a `which_children` /
`get_childspec` reply could not be parsed into the typed
`ChildEntry` shape. Carries the `TermDescription` from `erly-etf`
identifying which entry slot failed and what shape it had.
`MissingCountKey`: `count_children`'s map reply was missing one of
the required keys (`specs`, `active`, `supervisors`, `workers`).
`MalformedCountValue`: `count_children`'s map reply contained the
expected key but its value was not a non-negative integer.
`SpawnNotNegotiated`: an erpc entry point was invoked against an `Rpc`
built with `spawn_negotiated = false`. erpc requires `DFLAG_SPAWN` to
have been negotiated at the dist handshake; construct the `Rpc` via
`Rpc::new(local, true)` only when the adapter's `negotiated_flags()`
contains `DFlag::Spawn`.
`RpcTimeout`: round-trip exceeded the per-call timeout (default 5 s).
`NodeDown`: dist channel closed before reply arrived, or adapter send
error drained wakers (see *Notes on design choices*).
`ChildMutationFailed`: one of the destructive verbs (`restart_child`,
`terminate_child`, `delete_child`, `start_child`) returned a structured
failure reason from the supervisor (`already_present`, `not_found`,
`running`, `restarting`, `simple_one_for_one`, or a `{error, ...}`
start failure). Carries `ChildMutationReason` from the codec.
`ZeroCreation`: the supplied `HandshakeIdentity` carried `creation == 0`
per ADR 0012.
`DriverGone`: the async driver task exited unexpectedly while a call was
in flight. Not present in the blocking sibling's error type.

`From<DriveError<A::Error>>` and `From<SupervisorError>` are both
implemented. `BadRpc` is lifted top-level by the `From<SupervisorError>`
impl; all other codec variants pass through to their matching client
variants. Explicit `match` arm (not `#[from]`) per the family convention.

### Re-exports

Everything the client's own surface hands a caller is nameable from this
crate's root, including the types reachable one step further in, as a
public field or variant payload of a type the client itself hands over.
The forwarded set matches the blocking sibling's shape: both forward the
codec's typed shapes only, and neither forwards its encoders, parsers,
term builders, `RpcEnvelope` or `SupervisorError`. The two lists still
differ in membership, because each crate forwards the closure its own
signatures reach.

- The `erly-supervisor` codec typed shapes, including `TermDescription`,
  `ChildStart` (the argument of `ChildSpec`'s only constructor) and
  `ChildModules` (a public field of the `ChildInfo` that
  `which_children` / `which_child` return, so matching on a returned
  value needs it). The latter is exercised by
  `tests/reply_unwrapping.rs::which_children_modules_field_is_matchable_through_this_crate_alone`.
- `AsyncAdapter`, `DFlags`, `HandshakeIdentity`, `HandshakeRole`,
  `PeerInfo` (from `erly-erldist`) and `ConnectOptions`,
  `DistTokioError` (from `erly-erldist-tokio`) -- `AsyncAdapter` is the
  bound on `SupervisorClient`'s own generic parameter and
  `DistTokioError` is the `Connect` error payload.
- `ClosedReason`, `ShutdownResult` (from `erly-rpc-tokio`) and `Rpc`,
  `SpawnNotNegotiated`, `ZeroCreation` (from `erly-rpc`).
- `Term` (from `erly-etf`), `Atom`, `NodeName`, `Pid` (from
  `erly-symbols`) -- the query surface's own argument and return types.

## Out of scope

### Out of domain

- **Blocking I/O.** Handled by the sibling crate `erly-supervisor-blocking`.
  This crate is tokio-only.
- **Sans-io codec.** Encoders, decoders, typed reply shapes, and codec error
  type live in `erly-supervisor`. Adding any of those here would conflate
  concerns ADR 0017 separated.
- **Connection pooling.** Out of domain; compose with `erly-dist-pool-tokio`.
- **TLS transport.** Out of domain; pass a TLS adapter via `with_adapter`
  or compose at the pool tier.
- **Wire-format hardening / DoS resistance.** Per the trust model: this
  crate trusts its peer is cookie-authenticated.

### Deferred (with engineering reason)

- **Differential oracle against OTP.** ADR 0016 carve-out: `erly-supervisor-tokio`
  is an adapter crate that threads `AsyncClient` RPC over the `erly-supervisor`
  codec without reinterpreting the wire format. Wire-format correctness is
  pinned by `erly-supervisor`'s decoders (integration-tested via
  `erly-supervisor-blocking::tests/realotp.rs`). No committed oracle file is
  needed at this tier; the `realotp` coverage lives in the blocking sibling.
- **`tests/realotp.rs`.** Same engineering reason as the oracle entry
  above: this crate is an ADR-0016 adapter over the `erly-supervisor`
  codec, so a parallel async harness test would exercise identical wire
  shapes to the blocking sibling's `tests/realotp.rs` without surfacing
  different-runtime failure modes. The async-specific failure paths
  (`NodeDown` on adapter send error, `DriverGone` on driver exit) are
  covered by `tests/reply_unwrapping.rs` against `MockAsyncAdapter`.
  Lands when the async drive loop grows behaviour (timer cancellation,
  multi-call interleaving) that the mock cannot exercise faithfully.
- **Node-bound construction.** Per ADR 0025, the entry point lives on
  `erly-node-tokio::Node` as `Node::start_supervisor_tokio`; it is shipped.

## Definition of done for v0.1

- [x] `SupervisorClient::connect`, `with_adapter` present; `connect`
  performs dist handshake + local-caller synthesis via `erly-erldist-tokio`
  per ADR 0022.
- [x] All eight async BIFs implemented: `which_children`,
  `count_children`, `get_childspec`, `get_callback_module`, `restart_child`,
  `terminate_child`, `delete_child`, and `start_child`, with both raw and
  typed child-spec methods for `start_child/2`.
- [x] Destructive verbs have doc-comments marking them destructive.
- [x] `SupervisorClientError` implements `From<DriveError<A::Error>>` and
  `From<SupervisorError>`; lifts `BadRpc` top-level; adds `Connect`,
  `Adapter`, `RpcTimeout`, `NodeDown`, `ZeroCreation`, `DriverGone`,
  `SpawnNotNegotiated`.
- [x] `tests/reply_unwrapping.rs` (30 async tests): happy-path drive-loop
  sanity tests for all eight BIFs, `get_childspec` not-found (`Ok(None)`),
  malformed reply paths for the three query BIFs, adapter send error
  (`NodeDown`), per-destructive-verb `ChildMutationFailed` and `BadRpc`
  paths.
- [x] `src/error.rs` inline tests (10): `From` impl round-trips, display
  assertions, and timeout / node-down / adapter / connect variant checks.
- [x] Layer 5 entry in `crates/xtask/src/main.rs::layer_map`.
- [x] `just gate` passes.
- [x] `cargo clippy -p erly-supervisor-tokio --all-targets -- -D warnings`
  passes.
- [x] This scope doc present, sections complete.

## Trust model

Inherits from `erly-supervisor` (format-crate tier: decode errors surface
as typed values, not panics) and from `erly-erldist-tokio` (authenticated-
peer tier for the connection). The tokio client trusts the remote node is
one the caller chose to connect to. Same-access caveat: a user attacking
their own toolchain is out of scope.

## Performance budget

Same workload as `erly-supervisor` and `erly-supervisor-blocking`. The
tokio layer adds one round-trip latency per call (5-second default timeout);
the async runtime overhead is negligible compared to the network cost. No
caching; stateless per-call. The async driver task is spawned once at
`connect` and held for the lifetime of the client. No benchmark
gate at v0.1 (per ADR 0015, a measurement gate waits for a caller
that surfaces a perf-sensitive workload).

## Test strategy

**`tests/reply_unwrapping.rs`** (`MockAsyncAdapter`, 30 async tests).
Happy-path drive-loop sanity tests for each of the eight BIFs via
`MockAsyncAdapter`. Mirrors the blocking sibling's `tests/reply_unwrapping.rs`
with async shapes. Also covers:

- `start_child_typed` sends the complete typed child-spec option map and
  preserves `StartChildResult` failures.
- `get_childspec` with `{error, not_found}` returns `Ok(None)`.
- Malformed reply paths for `which_children`, `count_children`, and
  `get_childspec` surface as `UnexpectedReply`.
- Per-destructive-verb `ChildMutationFailed` paths (`restart_child`,
  `terminate_child`, `delete_child`).
- `BadRpc` detection for `restart_child` and `start_child`.
- Adapter send error surfaces as `NodeDown` (async-specific path; see
  *Notes on design choices*).

**`src/error.rs` inline tests (10).** Unit-level coverage of `From` impl
round-trips (`DriveError::Timeout -> RpcTimeout`, `DriveError::NodeDown ->
NodeDown`, `DriveError::SpawnNotNegotiated -> SpawnNotNegotiated`), display
assertions, `From<SupervisorError>` flattening of `BadRpc` and
`UnexpectedReply`, `From<SpawnNotNegotiated>`, and `Connect` error
propagation.

**Oracle posture.** ADR 0016 carve-out: this crate is an adapter over the
`erly-supervisor` codec's encode/decode surface. The codec's deferred
oracle (integration-tested via `erly-supervisor-blocking::tests/realotp.rs`)
covers the wire-format boundary. No committed oracle file needed at this
tier.

**Test gap: real-BEAM async integration.** The blocking sibling's
`tests/realotp.rs` covers all eight BIFs against a real BEAM. Adding a
parallel async integration test is deferred (see *Deferred* above).

## Runtime stance

Tokio async. `SupervisorClient::connect` spawns an `AsyncClient<A, _>`
driver task at construction time. Each BIF method call awaits
`AsyncClient::run_rpc` through the spawned task's channel. `close()` 
gracefully shuts down the driver task via `AsyncClient::shutdown`. No
blocking std I/O; no sync primitives. Cancellation-state-safe: dropping a
future in flight leaves the driver task consistent (per
`erly-rpc-tokio`'s contract); the dropped call's reply is discarded on the
driver side.

## Open questions

1. **Connection re-use across multiple `-tokio` families.** A tool builder
   driving cluster-style queries across multiple BIF families currently
   builds one client per family. A shared-connection abstraction is
   speculative ergonomics: no caller has surfaced multi-wrapper
   composition. Waits for a caller per `simplicity.md`.
2. **Supervision tree walk at the async live tier.** Recursive traversal
   (call `which_children`, extract child supervisor pids, recurse) is a
   live-tier composition that tool builders often want. A typed
   `tree_walk(sup_ref)` stream would compose the three query BIFs across
   a tree. Speculative ergonomics: no cluster-explorer or HCR-safety
   caller has surfaced a concrete traversal need.

## Notes on design choices

**`NodeDown` on async adapter send failure.** In the blocking client, an
adapter send error surfaces as `SupervisorClientError::Adapter` (the typed
error propagates up directly). In the async client, a send failure causes
the `AsyncClient` driver to drain all pending wakers with `Status::Unknown`,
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

**`BadRpc` is lifted top-level.** `From<SupervisorError>` lifts `BadRpc`
out of the codec's error space and into the client's top-level enum. The
remaining codec variants pass through to their matching client variants.
`#[from]` is not used because it cannot lift a single variant selectively;
the explicit `match` impl is canonical for this family per
`docs/stewardship/capability-family-shape.md`.

## Cross-references

Foundation primitives this tokio client composes with:

- **AsyncAdapter trait.** Canonical at `erly-erldist` (sans-io tier, next
  to `DistMessage` / `DistEvent`); concrete impl in
  `erly-erldist-tokio::DistConnection`. `SupervisorClient` is generic over
  the trait, so TLS or other transports work without code change at the call
  site.
- **Multi-peer.** Drive multiple `SupervisorClient` instances from a
  `erly-dist-pool-tokio::Pool` for cluster-wide supervision-tree queries.
- **Discovery + fan-out.** `erly-cluster-strategy` for peer discovery;
  `erly-cluster-fanout` for "snapshot every cluster member's `kernel_sup`
  children concurrently."
- **Blocking sibling.** `erly-supervisor-blocking` for the same BIF surface
  over a blocking adapter. Both clients expose the same method names and
  return the same codec types (`ChildInfo`, `ChildCounts`, etc.).
