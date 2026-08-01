# erly-erpc-host-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Local `erpc` participant hosted by `erly-node-blocking`. An `ErpcHost`
intercepts inbound `SPAWN_REQUEST` dist messages whose MFA is
`erpc:execute_call/4` (a call) or `erpc:execute_cast/3` (a cast), and
dispatches the work to a caller-supplied handler on a crossbeam-channel-backed
thread pool. For a call it allocates a local pid for the spawned process,
replies with `SPAWN_REPLY` carrying that pid, and delivers the result via
`Node::exit(pid, {Ref, return | throw | exit | error, ...})` -- the
monitor-down envelope that OTP's `erpc:call/4` unwraps and re-raises by class.
For a cast it runs the handler fire-and-forget: no `SPAWN_REPLY`, no exit
delivery (`erpc.erl::cast/4` lines 1243-1251).

The host is generic over `NodeSubstrate` (ADR 0034): it never binds to a
concrete `erly-node-blocking` `Node`. The same host logic serves
`erly-node-blocking`, `erly-node-tokio`, and a bring-your-own cooperative
scheduler (e.g. a BYO-substrate runtime). The inbound spawn-request sub-protocol crosses the
seam via `SubstrateEvent::SpawnRequest` + `reply_spawn_request` (ADR 0035).

**Peer-OTP range:** OTP 23+. `erpc` requires `DFLAG_SPAWN` (introduced in
OTP 23). The four exit-reason shapes (`return`, `throw`, `exit`, `error`)
are documented at `erpc.erl::execute_call/4` lines 1260-1278 and have been
stable across the supported range.

---

## Scope

### In scope

- `ErpcHost::build(handler_fn, worker_threads) -> Self`
  -- constructs the host with a worker thread pool. There is **no**
  `SpawnHandler` to install: the host is driven entirely by
  `SubstrateEvent::SpawnRequest` events (ADR 0035 event model). Returns just
  the host.
- `handler_fn: Fn(ErpcCall) -> R + Send + Sync + 'static` where
  `R: Into<ErpcOutcome>` -- the caller's handler. Receives a decoded
  `ErpcCall { ref_: Option<Ref>, module, function, args: Arc<Term>, from }`
  (`ref_` is `Some` for a call, `None` for a cast). Borrow the opaque argument
  list with `call.args.as_ref()`. The shared, immutable argument tree lets the
  host retain the original call context for a possible error stack without
  deep-cloning every successful request. The handler returns anything
  convertible into an `ErpcOutcome`. A bare `Term` is taken as
  `ErpcOutcome::Return` (the common success-only handler needs no change), or
  an explicit `ErpcOutcome` selects the exit-reason class the caller observes:
  `Return` / `Throw` / `Exit` / `ErpcError` / `Error`
  (`erpc.erl::execute_call/4` lines 1260-1277).
  `ErpcError(reason)` is a protocol failure and makes the caller raise
  `error({erpc, reason})`; `Error(reason)` is an application exception and
  includes a synthetic Erlang stack. Panics inside the
  handler are caught (`catch_unwind` with `AssertUnwindSafe`) and translated
  to the OTP `{Ref, error, erpc_panic, [{M, F, A, []}]}` exit shape (the
  single synthetic stack frame OTP's `trim_stack/4` guarantees; never an
  empty stack).
- Thread pool: `worker_threads` worker threads (clamped to `>= 1`) share a
  `crossbeam-channel` work queue (`Mutex<Receiver<WorkItem>>` for racing-
  free pulls). Pool sizes are immutable post-build; the pool tears down when
  the host is dropped.
- `ErpcHost::handle_event<S: NodeSubstrate>(&mut S, SubstrateEvent) -> Result<Vec<ErpcEvent>, ErpcHostError<S::Error>>`
  -- the substrate-neutral entry point (a foreign driver / a BYO-substrate runtime calls this).
  On a `SubstrateEvent::SpawnRequest`:
  - A **call** (`erpc:execute_call/4`, decoding `[Ref, M, F, ArgList]`)
    allocates `substrate.local_pid()`, enqueues the work to the pool FIRST,
    and only then replies `SpawnResponse::accepted(pid)`. If the pool is shut
    down the enqueue fails, so it replies `Refused` instead (the erpc caller
    fails fast via `{spawn_reply, ReqId, error, Reason}` rather than
    monitoring a process that never emits a DOWN) and surfaces
    `ErpcEvent::PoolShutdown`.
  - A **cast** (`erpc:execute_cast/3`, decoding `[M, F, ArgList]`) is
    dispatched fire-and-forget: the handler runs but **no** `SPAWN_REPLY` is
    sent and **no** result exit signal is delivered, matching OTP's
    `erpc:cast/4` (spawns with `[{reply, no}]` and no monitor, `erpc.erl`
    lines 1243-1251). A cast that cannot be enqueued is dropped (fire-and-
    forget has no channel to fail the caller on) with `ErpcEvent::PoolShutdown`
    still surfaced.
  - A non-erpc MFA or malformed args is refused via
    `reply_spawn_request(&request.ref_, &request.from,
    SpawnResponse::refused_system_limit())`
    (the `&request.from` requester is OTP's `DOP_SPAWN_REPLY` `To`).
  - There is no shared pending map: the decode + decide + reply all happen in
    one place (the event model removed the `Arc<Mutex<SharedState>>` the old
    synchronous handler shared with the drive loop).
- `ErpcHost::handle_node_events(Vec<NodeEvent>, &mut Node) -> Result<Vec<ErpcEvent>, ErpcHostError<NodeError>>`
  -- the concrete blocking convenience: bridges each `NodeEvent::SpawnRequest`
  into a `SubstrateEvent::SpawnRequest` and threads it through `handle_event`.
  It consumes the event vector so decoded request payloads move into the
  handler path rather than being copied.
- `ErpcHost::drain_results<S: NodeSubstrate>(&mut S) -> Result<usize, ErpcHostError<S::Error>>` --
  drains completed `(pid, result_term)` pairs from the results channel and
  delivers each via `substrate.exit(pid, result_term)`. Returns the count.
- Result envelope construction (`build_outcome_term`, by outcome class,
  `erpc.erl::execute_call/4` lines 1260-1277):
  - `Return(v)`: `{Ref, return, v}` (line 1262).
  - `Throw(r)`: `{Ref, throw, r}` (line 1265). The caller re-throws `r`.
  - `Exit(r)`: `{Ref, exit, r}` (line 1267). The caller re-raises
    `exit({exception, r})`.
  - `ErpcError(r)`: `{Ref, error, {erpc, r}}` (line 1271). The caller raises
    `error({erpc, r})` directly.
  - `Error(r)`: `{Ref, error, r, [{M, F, A, []}]}` (line 1274). The caller
    re-raises `error({exception, r, Stack})`.
  - Panic: `{Ref, error, erpc_panic, [{M, F, A, []}]}` -- a Rust panic has no
    Erlang reason, so the sentinel atom `erpc_panic` fills the `error` shape.
  - `[{M, F, A, []}]` is the single synthetic stack frame OTP's `trim_stack/4`
    collapses the `erpc:execute_call` cut frame to (`erpc.erl` lines
    1322-1331; the minimum is one frame, never `[]`). Producing a real Rust
    backtrace inside that frame is deferred (see Out of scope).
`ErpcCall` and `ErpcOutcome` are defined in `erly-erpc-host-core` and
re-exported here, so a handler written against either bridge names the
same types.

- `ErpcOutcome` (public enum): `Return(Term)` / `Throw(Term)` / `Exit(Term)`
  / `ErpcError(Term)` / `Error(Term)`, with `impl From<Term> for
  ErpcOutcome` (a bare `Term` is a `Return`). `ErpcError` is distinct from
  `Error` because OTP gives protocol failures and application exceptions
  observably different exception shapes.
- `ErpcCall` (public struct): the decoded erpc payload
  `{ ref_: Option<Ref>, module, function, args: Arc<Term>, from }`. `ref_` is
  the erpc correlation reference embedded in the exit-reason tuple -- `Some`
  for a call, `None` for a cast (which carries no correlation reference) --
  and is distinct from the spawn-request `Ref` (the monitor ref OTP's
  `erpc:call` waits on).
- `ErpcEvent::PoolShutdown` -- surfaced when the work-send channel is
  closed (worker threads gone).
- `ErpcHostError<E>`: `Substrate(#[source] E)`. Generic over the substrate
  error (typed source preserved); `E = NodeError` on the concrete `Node`.
  Pool shutdown is surfaced as `ErpcEvent::PoolShutdown` (above), not an
  error variant.

### Out of scope

#### Out of domain

- **Built-in handler-registry / dispatch table**: the host is intentionally a
  single `Fn(ErpcCall) -> Term` dispatch. Callers that want to route by MFA
  build their own dispatch inside the handler; the host does not impose a
  registry shape.
- **OTP `erpc_server`-style supervised lifecycle**: the host has no
  supervision tree; the caller owns the lifecycle. Composes with
  `erly-supervisor-host-blocking` if the caller wants OTP-style supervision
  around the worker pool.
- **Thread ownership of the drive loop**: the host owns the thread pool (an
  internal implementation detail) but does not own the drive loop that calls
  `handle_node_events` / `drain_results`; callers drive from their
  `Node::poll` loop on the node's owning thread.

#### Deferred (with engineering reason)

- **`spawn_request_abandon` (OTP 26+)**: OTP 26 added a cancellation message
  to the spawn-request protocol that lets the caller withdraw an in-flight
  request. Implementing this requires the substrate (`erly-node-substrate`)
  to surface a new `SubstrateEvent` variant for abandon messages, which has
  not yet been added to the enum, and the host to track in-flight requests
  so the queued work can be cancelled. Blocked on the substrate event-model
  extension.

#### Speculative ergonomics (not shipped)

- **Real Rust stack traces in the error envelope**: the inner `[]` of the
  single synthetic frame in `{Ref, error, erpc_panic, [{M, F, A, []}]}` is
  the OTP stack-trace slot. The crate fills the one synthetic frame OTP's
  `trim_stack/4` guarantees (`erpc.erl` lines 1322-1323), which is
  OTP-faithful. Producing real Rust panic backtraces in Erlang-shape frames
  is diagnostic sugar on the correct envelope; the output shape
  (frame-walking dependency vs textual fallback) depends on the caller's
  diagnostic needs.
- **Proactive pool-death observability**: the host surfaces
  `ErpcEvent::PoolShutdown` reactively when a work-send fails because the
  pool has collapsed. A proactive health signal (detecting pool collapse
  before the next inbound request arrives) would require background
  `JoinHandle` monitoring. The reactive signal is correct; proactive
  monitoring is sugar whose deployment shape (separate thread vs
  caller-driven) depends on the caller's drive-loop topology.

### Known gaps

- **`noconnection` mid-call handling**: when the requesting peer
  disconnects before the work completes, the `substrate.exit(pid, result)`
  call in `drain_results` fails and the error is returned to the caller's
  drive loop. OTP's `erpc` surfaces `noconnection` to the *calling* process
  (the caller's `erpc:call` sees `error({erpc, noconnection})` via the
  monitor `'DOWN'`, `erpc.erl::result/4` line 1383-1384) and the server side
  simply cannot deliver -- there is nothing for the host to *encode*. The
  OTP-faithful server behaviour is to silently drop the undeliverable result
  rather than propagate an error. The blocker is that the generic
  `NodeSubstrate::Error` (type `E`) carries no "peer gone / noconnection"
  discriminant the host could branch on: dropping *all* exit-delivery errors
  would also swallow genuine substrate faults. Closing this needs a typed
  `noconnection` signal on the substrate seam (an `erly-node-substrate`
  extension), not host-local logic. Blocked on the substrate error-model
  extension.

Note: the `success_only` / `error_only` spawn-request reply modes are **not**
an erpc concern -- `erpc:call` always spawns with the default `{reply, yes}`
and `erpc:cast` with `{reply, no}`, both of which the host now honours (call
replies + delivers; cast does neither). General reply-mode handling for
arbitrary `spawn_request` traffic is out of this crate's domain.

---

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Node`, `NodeError`, `NodeEvent` (from `erly-node-blocking`) -- the
  node, mailbox and event types this bridge's public functions take and
  return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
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

Runtime-specific at the host tier: depends on `erly-node-blocking`
for the concrete `handle_node_events` bridge, while `handle_event` and
`drain_results` are generic over `NodeSubstrate`. The thread pool
(`crossbeam-channel`) is a blocking I/O-tier concern. No async runtime
dependency.

---

## Definition of done

v0.1 ships:

- `ErpcHost::build`, `handle_event`, `handle_node_events`, `drain_results`
  as declared in Scope above, all generic over `NodeSubstrate` (ADR 0034).
- `ErpcCall`, `ErpcOutcome`, `ErpcEvent::PoolShutdown`, `ErpcHostError<E>`
  public types.
- Result-envelope construction for `return` / `throw` / `exit` / `error` (and
  the `erpc_panic` sentinel) shapes, plus cast fire-and-forget dispatch,
  verified against `erpc.erl` lines 1260-1277 (call exit shapes), lines
  1243-1251 / 1284-1298 (cast), and lines 1322-1331 (single synthetic frame).
- Unit tests in `tests/dispatch.rs` over `StubSubstrate` (no concrete-Node
  dependency), including cast (no reply, no exit) and non-`return` outcome
  dispatch.
- `tests/realotp.rs`: live differential -- a real OTP-issued `erpc:call/4`
  round-trips through the substrate-generic host and the OTP caller observes
  the handler return value. This test IS the ADR-0036 "Owns" oracle for this
  crate (see Test strategy and ADR 0036 exemplar table).

---

## Performance budget

- **Workload:** moderate request rate (hundreds to thousands per second)
  with handler work dominated by user code.
- **Budget:** pool dispatch is `O(1)` lock-protected channel send; the
  bounded crossbeam channel (256 work slots, 1024 result slots) provides
  back-pressure. Worker contention scales with `worker_threads`; tune to
  match the caller's CPU budget.
- Node events move through the bridge, and decoded request arguments enter one
  `Arc<Term>`. Calls share that immutable tree between the handler and the
  retained OTP error context, while casts move their sole owner into the
  handler. Successful calls and casts therefore make no deep argument copy;
  only an actual `Error` or panic clones the tree once to materialize the
  required `{M,F,A,[]}` stack frame. Request classification borrows the module
  atom text, and reply/refusal construction clones shared handles for cached
  protocol atoms rather than allocating their text per call.
- Deferred benchmarks per ADR 0015.

---

## Test strategy

ADR-0036 oracle posture: **Owns**. The
`{Ref, return | throw | exit | error | erpc_panic, ...}` exit-reason envelope
is built by this host, not by a codec sibling. The live
differential in `tests/realotp.rs` -- a real OTP-issued `erpc:call/4` calling
through the substrate-generic `ErpcHost` and the OTP caller observing the
handler return value via the spawned pid's `'DOWN'` reason -- IS the oracle.
It pins the wire shape against a real OTP peer. This is the same "Owns"
posture as `erly-pg-host-core`'s `tests/oracle.rs`. See ADR 0036 for the
host-crate oracle-carve-out framing and the exemplar table.

Interim pinning (cross-substrate state-machine tests per ADR 0036 criterion
3a/3c):

- `tests/dispatch.rs` -- unit tests over the foreign `StubSubstrate`
  (no concrete-Node dependency in tests), covering accept/refuse, cast
  (no reply, no exit), and non-`return` outcome dispatch.
- `tests/realotp.rs` -- live OTP differential; self-skips without a BEAM
  toolchain (OtpFixture discipline, never `#[ignore]`).

---

## Open questions

- **Benchmarks** (deferred per ADR 0015): a meaningful budget number
  requires profiling showing host dispatch on a measured-hot path in a
  real workload. Not a v0.1 blocker.

---

## Design notes

### Event model, not a synchronous handler

The node auto-defers every inbound `SPAWN_REQUEST`, stashing a reply handle
keyed by `request.ref_` and surfacing `NodeEvent::SpawnRequest` (bridged to
`SubstrateEvent::SpawnRequest`). The host answers it in its own event loop and
replies by ref via `reply_spawn_request`. There is no synchronous `SpawnHandler`
callback and no sentinel-handle / drop-guard machinery -- the node owns the
stashed reply context, and an unanswered request leaves the peer's spawn monitor
pending, exactly as OTP does for an unanswered `spawn_request`. The
`reply_spawn_request` reply is sent immediately, since the host holds
`&mut substrate` in the drive loop (the ADR-0023 `NodeReplyHandle` cross-thread
reply mechanism was cut from the seam -- no caller needed it once replies come
from the drive loop; ADR 0035 update note).

### No shared pending map

The pre-seam design carried an `Arc<Mutex<SharedState>>` `pending` map that the
synchronous `SpawnHandler` (running on the node's signal thread) populated and
the drive loop drained. The event model removed it: decode + decide + reply all
happen in one place (`handle_event`), so the host holds only the pool channels.
The SPAWN_REQUEST's own ref (`request.ref_`, the `ReqId`) is what the host
replies by; the embedded erpc correlation ref (`Res`, = `call.ref_`) is kept in
the `ErpcCall` for building the exit-reason term later.

### Pool send is fallible

If all worker threads have exited (the pool was dropped), `work_tx.send`
returns `Err`. The host surfaces this as `ErpcEvent::PoolShutdown` rather
than aborting `handle_event`; the caller's drive loop must decide
whether to tear down the host.

### `is_loaded` / `get_object_code` are not erpc

This crate handles `erpc:execute_call/4` and `erpc:execute_cast/3` only. The
`code_server` query paths live in `erly-code-host-blocking`.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-substrate` | 6 | The seam: `NodeSubstrate`, `SubstrateEvent::SpawnRequest`, spawn value types |
| `erly-node-blocking` | 7 | Concrete blocking driver: `NodeEvent::SpawnRequest` bridge for `handle_node_events` |
| `erly-symbols` | 1 | `Atom`, `NodeName`, `Ref`, `Pid` |
| `erly-etf` | 2 | `Term` (args decoding, exit-reason construction, `ErpcOutcome`) |
| `thiserror` | -- | error derive |
| `crossbeam-channel` | -- | bounded work / results channels |

Dev: `erly-epmd-blocking` (for `NodeConfig` construction in tests),
`erly-node-substrate-conformance` (foreign `StubSubstrate` for the generic-path
tests), `erly-otp-harness` (realotp differential).

---

## Test coverage

`tests/dispatch.rs` -- unit tests driving the generic `handle_event` over the
foreign `StubSubstrate` (which records each `reply_spawn_request`):

- `non_erpc_mfa_is_refused`, `wrong_arity_is_refused`, `wrong_module_is_refused`,
  `malformed_args_list_is_refused` -- each yields a `Refused` reply recorded by
  the stub.
- `erpc_execute_call_is_accepted` -- a valid `erpc:execute_call/4` yields an
  `Accepted` reply.
- `erpc_request_dispatches_and_drains` -- end-to-end over the stub: accept ->
  pool dispatch -> `drain_results` delivers one result.
- `cast_request_produces_no_reply_and_no_exit` -- an `erpc:execute_cast/3`
  request runs the handler but records no `SPAWN_REPLY` and drains no exit.
- `throw_outcome_dispatches_and_drains` -- a handler returning
  `ErpcOutcome::Throw` still dispatches and drains one result.
- `panicking_handler_still_drains_error_result` -- a panicking handler still
  drains an error result rather than hanging.
- `handle_node_events_bridges_node_event` -- the concrete `Node` bridge
  (`NodeEvent::SpawnRequest` -> `SubstrateEvent::SpawnRequest`).
- `drain_results_is_noop_when_empty`.

`tests/realotp.rs` -- the live differential: a real OTP-issued `erpc:call/4`
lands as a `SPAWN_REQUEST`, is decoded / dispatched / replied / drained through
the substrate-generic host, and the OTP caller observes the handler's return
value via the spawned pid's `'DOWN'` reason. Self-skips without a BEAM
toolchain (OtpFixture discipline, never `#[ignore]`).

**Decode and envelope unit tests** live in `erly-erpc-host-core`, next to
the `decode_erpc_request` classifier and the `build_outcome_term` encoder
this crate calls: the classification cases (`Call` / `Cast` / `Refuse`,
wrong arity, wrong argument-list length, non-list args, non-`Ref`
correlation element) and the exit-shape cases (return / throw / exit /
error with the one-frame stack / erpc-error / panic), each pinned against
`erpc.erl::execute_call/4` lines 1260-1277. This crate's own suites cover
the runtime-specific half: pool dispatch, panic capture, and result drain.

### End-to-end round-trip against real OTP

The host delivers the erpc result by calling `Node::exit(pid, exit_term)` on
the local pid it allocated for the spawned process. `erly-node-blocking`
registers the requesting remote pid as a monitor of that pid when the
inbound `SPAWN_REQUEST` carries the monitor flag, and on exit emits a remote
`MONITOR_P_EXIT` / `PAYLOAD_MONITOR_P_EXIT` (payload variant gated on
`DFlag::ExitPayload`) -- so the OTP `erpc:call` reads the result from the
`'DOWN'` reason exactly as it does against a native node. The `realotp.rs`
test asserts the full round-trip: a real OTP-issued `erpc:call/4` observes the
handler's return value (not merely that the host decoded and drained the
request). Verified live against the `mise.toml`-pinned toolchain.
