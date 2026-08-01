# erly-erpc-host-tokio

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Local `erpc` participant hosted by `erly-node-tokio`. Async sibling of
`erly-erpc-host-blocking`. An `ErpcHost` intercepts inbound `SPAWN_REQUEST`
messages whose MFA is `erpc:execute_call/4` (a call) or `erpc:execute_cast/3`
(a cast), dispatching the work to a caller-supplied async handler on a tokio
task. For a call it allocates a local pid, replies with `SPAWN_REPLY` carrying
that pid, and delivers the result via `substrate.exit(pid, result_term)`. For
a cast it runs the handler fire-and-forget: no `SPAWN_REPLY`, no exit delivery
(`erpc.erl::cast/4` lines 1243-1251).

The host is generic over `NodeSubstrate` (ADR 0034), driven entirely by
`SubstrateEvent::SpawnRequest` events (ADR 0035 event model). There is no
`SpawnHandler` to install.

**Peer-OTP range:** OTP 23+. See `docs/crates/erly-erpc-host-blocking.md`
for the protocol contract.

## Scope

### In scope

- `ErpcHost::build(handler_fn) -> Self`
  -- constructs the host with the default reply-channel capacity
  (`DEFAULT_REPLY_CHANNEL_CAPACITY = 1024`). There is **no** `SpawnHandler` to
  install: the host is driven entirely by `SubstrateEvent::SpawnRequest` events
  (ADR 0035 event model). Returns just the host.
- `ErpcHost::build_with_reply_channel_capacity(handler_fn, capacity) -> Self`
  -- identical to `build` except the internal bounded results channel is
  created with `capacity` slots. Panics if `capacity` is 0.
- `DEFAULT_REPLY_CHANNEL_CAPACITY: usize = 1024`
  -- the default capacity for the bounded results channel.
- `handler_fn: Fn(ErpcCall) -> Fut + Send + Sync + 'static` with
  `Fut: Future<Output = R> + Send + 'static` where `R: Into<ErpcOutcome>` --
  the caller's async handler. A bare `Term` output is taken as
  `ErpcOutcome::Return`; an explicit `ErpcOutcome` selects the exit-reason
  class the caller observes (`Return` / `Throw` / `Exit` / `ErpcError` /
  `Error`,
  `erpc.erl::execute_call/4` lines 1260-1277). Panics inside the handler are
  caught and translated to the OTP `{Ref, error, erpc_panic, [{M, F, A, []}]}`
  exit shape (the single synthetic stack frame OTP's `trim_stack/4`
  guarantees; never an empty stack).
- `ErpcHost::handle_event<S: NodeSubstrate>(&mut self, substrate: &mut S, event: SubstrateEvent) -> Result<(), ErpcHostError<S::Error>>`
  -- the substrate-neutral entry point. On a `SubstrateEvent::SpawnRequest`:
  - A **call** (`erpc:execute_call/4`, decoding `[Ref, M, F, ArgList]`)
    allocates `substrate.local_pid()`, replies `SpawnResponse::accepted(pid)`,
    and spawns the handler future on a tokio task.
  - A **cast** (`erpc:execute_cast/3`, decoding `[M, F, ArgList]`) is
    dispatched fire-and-forget: the handler future runs but **no**
    `SPAWN_REPLY` is sent and **no** exit signal is delivered, matching OTP's
    `erpc:cast/4` (`[{reply, no}]`, no monitor; `erpc.erl` lines 1243-1251).
  - A non-erpc MFA refuses with reason `system_limit`, a malformed argument
    list refuses with `argument_list_decode_failure` via
    `substrate.reply_spawn_request(&request.ref_, &request.from,
    SpawnResponse::refused(reason))`
    (the `&request.from` requester is OTP's `DOP_SPAWN_REPLY` `To`).
  - There is no shared pending map: decode + decide + reply all happen in one
    place.
- `ErpcHost::handle_node_events<S: NodeSubstrate>(&mut self, events: Vec<NodeEvent>, substrate: &mut S) -> Result<(), ErpcHostError<S::Error>>`
  -- the concrete async convenience: bridges each `NodeEvent::SpawnRequest`
  into a `SubstrateEvent::SpawnRequest` and threads it through `handle_event`.
  It consumes the event vector so decoded request payloads move into the
  handler path rather than being copied.
- `ErpcHost::drain_results<S: NodeSubstrate>(&mut self, substrate: &mut S) -> Result<usize, ErpcHostError<S::Error>>`
  -- drains completed `(pid, result_term)` pairs from the results channel and
  delivers each via `substrate.exit(pid, result_term)`. Returns the count.
- Result envelope construction (`build_outcome_term`, by outcome class,
  `erpc.erl::execute_call/4` lines 1260-1277): `Return(v)` -> `{Ref, return, v}`;
  `Throw(r)` -> `{Ref, throw, r}`; `Exit(r)` -> `{Ref, exit, r}`; `Error(r)` ->
  `{Ref, error, r, [{M, F, A, []}]}`; `ErpcError(r)` ->
  `{Ref, error, {erpc, r}}`; panic -> `{Ref, error, erpc_panic,
  [{M, F, A, []}]}`. `ErpcError` is a protocol failure and makes the caller
  raise `error({erpc, r})` directly; `Error` is an application exception.
  Matches the blocking sibling's wire shape.
`ErpcCall` and `ErpcOutcome` are defined in `erly-erpc-host-core` and
re-exported here, so a handler written against either bridge names the
same types.

- `ErpcOutcome` (public enum): `Return(Term)` / `Throw(Term)` / `Exit(Term)`
  / `ErpcError(Term)` / `Error(Term)`, with `impl From<Term> for ErpcOutcome`
  (a bare `Term` is a `Return`). Shared with the blocking sibling.
- `ErpcCall` (public struct): the decoded erpc payload, shared with the
  blocking sibling: `ref_: Option<Ref>` (`Some` for a call, `None` for a
  cast), `module`, `function`, immutable shared `args: Arc<Term>`, `from`.
  Borrow the opaque argument list with `call.args.as_ref()`.
- `ErpcHostError<E>`: `Substrate(#[source] E)`. Generic over the substrate
  error (typed source preserved); `E = NodeError` on the concrete
  `handle_node_events` path.
  - Note: there is no `ErpcEvent::RuntimeShutdown` or `PoolShutdown` variant.
    The tokio async handler spawns tasks via `tokio::spawn`; there is no worker
    thread pool and no pool-death failure mode analogous to the blocking
    sibling's crossbeam pool.

### Out of scope

#### Out of domain

- **Built-in handler-registry / dispatch table**: the host is intentionally a
  single `Fn(ErpcCall) -> Fut` dispatch. Callers that want to route by MFA
  build their own dispatch inside the handler; the host does not impose a
  registry shape.
- **OTP `erpc_server`-style supervised lifecycle**: the host has no
  supervision tree; the caller owns the lifecycle.
- **Task ownership of the drive loop**: callers drive from their async loop,
  calling `handle_node_events` / `drain_results` from their own
  `tokio::select!` / `loop { node.substrate().await; ... }` structure.

#### Deferred (with engineering reason)

- **`spawn_request_abandon` (OTP 26+)**: same as blocking sibling. Blocked
  on `erly-node-substrate` adding a `SpawnRequestAbandon` event variant
  to `SubstrateEvent`.

#### Speculative ergonomics (not shipped)

- **Real Rust stack traces in the error envelope**: same as blocking
  sibling. The synthetic frame from `trim_stack/4` is OTP-faithful;
  real Rust panic backtraces are diagnostic sugar on the correct
  envelope.

### Known gaps

- **`noconnection` mid-call handling**: same as the blocking sibling. When
  the requesting peer disconnects before the work completes,
  `substrate.exit(pid, result)` in `drain_results` fails and the error is
  returned to the drive loop. OTP surfaces `noconnection` to the *calling*
  process (`erpc.erl::result/4` lines 1383-1384); the server side simply
  cannot deliver -- there is nothing for the host to *encode*. The
  OTP-faithful server behaviour is to silently drop the undeliverable result,
  but the generic `NodeSubstrate::Error` carries no "peer gone / noconnection"
  discriminant to branch on (dropping all exit-delivery errors would swallow
  genuine faults). Blocked on a typed `noconnection` signal on the substrate
  seam (an `erly-node-substrate` extension), not host-local logic.

Note: the `success_only` / `error_only` spawn-request reply modes are **not**
an erpc concern -- `erpc:call` always spawns with `{reply, yes}` and
`erpc:cast` with `{reply, no}`, both now honoured. General reply-mode handling
for arbitrary `spawn_request` traffic is out of this crate's domain.

---

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `NodeEvent` (from `erly-node-tokio`) -- the node, mailbox and event
  types this bridge's public functions take and return.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.
- `Term` (from `erly-etf`) and `Atom`, `MonitorTarget`, `Pid`, `Ref` (from
  `erly-symbols`) -- the payload and identity halves of that same
  vocabulary.

## Runtime stance

Runtime-specific at the host tier: depends on `erly-node-tokio` for the
concrete `handle_node_events` bridge, while `handle_event` and `drain_results`
are generic over `NodeSubstrate`. Task dispatch uses `tokio::spawn`; results
are delivered over a bounded `tokio::sync::mpsc::Sender` (capacity
`DEFAULT_REPLY_CHANNEL_CAPACITY` by default).

## Back-pressure

The reply channel is bounded. A handler task awaits delivery of its result into
the channel when it is full -- this is the back-pressure point. In normal
operation `drain_results` empties the channel every loop iteration; back-pressure
only engages when the drive loop is stalled. The bounded channel prevents
unbounded result accumulation when the caller is slow, which mirrors the
blocking sibling's natural back-pressure via `crossbeam::bounded`. Callers
that need a different bound pass a custom capacity to
`build_with_reply_channel_capacity`.

## Definition of done

v0.1 ships:

- `ErpcHost::build`, `handle_event`, `handle_node_events`, `drain_results`
  as declared in Scope above, all generic over `NodeSubstrate` (ADR 0034).
- `ErpcCall`, `ErpcOutcome`, `ErpcHostError<E>` public types (no `ErpcEvent`
  -- no pool to collapse).
- Result-envelope construction for `return` / `throw` / `exit` / `error` (and
  the `erpc_panic` sentinel) shapes plus cast fire-and-forget dispatch,
  matching the blocking sibling's wire shape.
- Unit tests in `tests/dispatch.rs` over `StubSubstrate` (no concrete-Node
  dependency; tokio tests use `#[tokio::test]`), including cast (no reply, no
  exit) and non-`return` outcome dispatch.
- `tests/realotp.rs`: live differential -- a real OTP-issued `erpc:call/4`
  round-trips through the substrate-generic host via a tokio `Node` and the
  OTP caller observes the async handler return value. This test IS the
  ADR-0036 "Owns" oracle for this crate (see Test strategy and ADR 0036
  exemplar table).

## Performance budget

Same as the blocking sibling: moderate request rate, dispatch dominated by
user code. Node events move through the bridge, and decoded request arguments
enter one `Arc<Term>`. Calls share that immutable tree between the handler and
the retained OTP error context, while casts move their sole owner into the
handler. Successful calls and casts therefore make no deep argument copy;
only an actual `Error` or panic clones the tree once to materialize the
required `{M,F,A,[]}` stack frame. Request classification borrows the module
atom text, and reply/refusal construction clones shared handles for cached
protocol atoms rather than allocating their text per call. Deferred benchmarks
per ADR 0015.

## Test strategy

ADR-0036 oracle posture: **Owns**. The
`{Ref, return | throw | exit | error | erpc_panic, ...}` exit-reason envelope
is built by this host, not by a codec sibling. The live
differential in `tests/realotp.rs` -- a real OTP-issued `erpc:call/4` calling
through the substrate-generic `ErpcHost` via a tokio `Node` and the OTP caller
observing the async handler return value via the spawned pid's `'DOWN'` reason
-- IS the oracle. See ADR 0036 for the host-crate oracle-carve-out framing and
the exemplar table.

Interim pinning (cross-substrate state-machine tests per ADR 0036 criterion
3a/3c):

- `tests/dispatch.rs` -- unit tests over the foreign `StubSubstrate`
  (no concrete-Node dependency; uses `#[tokio::test]`), covering
  accept/refuse, cast (no reply, no exit), and non-`return` outcome dispatch.
- `tests/realotp.rs` -- live OTP differential; self-skips without a BEAM
  toolchain (OtpFixture discipline, never `#[ignore]`).

## Open questions

- **Benchmarks** (deferred per ADR 0015): a meaningful budget number
  requires profiling showing host dispatch on a measured-hot path in a
  real workload. Not a v0.1 blocker.

## Dependencies

- `erly-node-substrate` (layer 6): `NodeSubstrate`, `SubstrateEvent::SpawnRequest`,
  spawn value types.
- `erly-node-tokio` (layer 7): `NodeEvent::SpawnRequest` bridge for
  `handle_node_events`.
- `erly-symbols` (layer 1): `Atom`, `Ref`, `Pid`.
- `erly-etf` (layer 2): `Term` for args decoding, exit-reason construction,
  and `ErpcOutcome`.
- `thiserror`: error derive.
- `tokio`: `sync`, `rt`, `macros`; `mpsc::channel` (bounded) for results.

Dev: `tokio` (`rt-multi-thread`, `macros`) for `#[tokio::test]`;
`erly-otp-harness` (realotp differential).

## Design notes

### Event model, not a synchronous handler

The node auto-defers every inbound `SPAWN_REQUEST`, stashing a reply handle
keyed by `request.ref_` and surfacing `NodeEvent::SpawnRequest` (bridged to
`SubstrateEvent::SpawnRequest`). The host answers it in its own event loop and
replies by ref via `substrate.reply_spawn_request`. There is no synchronous
`SpawnHandler` callback. This matches the blocking sibling's model exactly and
is what lets one `ErpcHost` type serve any `NodeSubstrate` implementor.

### Drive loop uses `Node::substrate().await`

The caller awaits `node.substrate().await` once per iteration to acquire a
`NodeSubstrateGuard`, then calls `handle_node_events` and `drain_results` on
the guard. The `await` is in the caller's loop; `handle_event` is sync.

### Generic over `NodeSubstrate`

`handle_event`, `handle_node_events`, and `drain_results` are all generic over
`S: NodeSubstrate`. The async handler dispatches via `tokio::spawn`; results
deliver via `substrate.exit`. There is no `ErpcEvent` type: the blocking
sibling's `ErpcEvent::PoolShutdown` covered a crossbeam-pool collapse, which
has no analog in the tokio task model.

### Public surface mirrors the blocking sibling

`ErpcHost::build`, `handle_event`, `handle_node_events`, `drain_results`,
`ErpcCall`, `ErpcHostError` all match the blocking sibling's shape (adapted for
async). The absence of `ErpcEvent` is the one divergence: the blocking sibling
surfaces `PoolShutdown` because it owns a fixed-size thread pool; the tokio
host delegates task lifecycle to the tokio runtime.

### Async handler signature

`F: Fn(ErpcCall) -> Fut + Send + Sync + 'static` with
`Fut: Future<Output = R> + Send + 'static` where `R: Into<ErpcOutcome>`. This
lets the caller hold async state (e.g., a tokio mutex on a shared dispatch
table, an async database client) without bouncing off a dispatch thread, and
select the exit-reason class via the returned `ErpcOutcome` (or a bare `Term`
for the common success path).

## Test coverage

`tests/dispatch.rs` -- unit tests driving the generic `handle_event`
and related methods over the foreign `StubSubstrate`:

- `non_erpc_mfa_is_refused`: handler rejects non-erpc MFAs.
- `erpc_execute_call_is_accepted`: valid `erpc:execute_call/4` is decoded,
  replies `Accepted`, and spawns the handler future.
- `wrong_arity_is_refused`: arity mismatch rejected.
- `wrong_module_is_refused`: wrong module name rejected.
- `erpc_request_dispatches_and_drains`: a deferred event sends `Accepted`,
  spawns the handler future, and drains the result.
- `cast_request_produces_no_reply_and_no_exit`: an `erpc:execute_cast/3`
  request runs the handler but records no `SPAWN_REPLY` and drains no exit.
- `throw_outcome_dispatches_and_drains`: a handler returning
  `ErpcOutcome::Throw` still dispatches and drains one result.
- `panicking_handler_still_drains_error_result`: panic translation still
  yields a completed result for `drain_results`.
- `handle_node_events_bridges_node_event`: the concrete `NodeEvent` bridge
  routes through `SubstrateEvent::SpawnRequest`.
- `drain_results_is_noop_when_empty`: empty result channel returns 0.
- `custom_reply_channel_capacity_accepts_and_drains`: `build_with_reply_channel_capacity`
  accepts and drains a request identically to the default constructor.

`tests/realotp.rs` covers a real OTP `erpc:call/4` caller reaching a visible
tokio node and receiving the async handler result. The drive loop uses
`node.substrate().await` to obtain a `NodeSubstrateGuard` and calls
`handle_node_events` / `drain_results` on it, exercising the full
`NodeSubstrate`-generic path against live OTP. Self-skips without a BEAM
toolchain (OtpFixture discipline, never `#[ignore]`).

**Decode and envelope unit tests** live in `erly-erpc-host-core`, next to
the `decode_erpc_request` classifier and the `build_outcome_term` encoder
this crate calls: the classification cases (`Call` / `Cast` / `Refuse`,
wrong arity, wrong argument-list length, non-list args, non-`Ref`
correlation element) and the exit-shape cases (return / throw / exit /
error with the one-frame stack carrying the argument list / erpc-error /
panic), each pinned against `erpc.erl::execute_call/4` lines 1260-1277.
This crate's own suites cover the runtime-specific half: `tokio::spawn`
dispatch, panic capture, and result drain.
