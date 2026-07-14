# erly-erpc-host-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Local `erpc` participant hosted by `erly-node-blocking`. An `ErpcHost`
intercepts inbound `SPAWN_REQUEST` dist messages whose MFA is
`erpc:execute_call/4`, dispatches the call to a consumer-supplied handler on
a crossbeam-channel-backed thread pool, allocates a local pid for the spawned
process, replies with `SPAWN_REPLY` carrying that pid, and delivers the result
via `Node::exit(pid, {Ref, return | error, ...})` -- the monitor-down envelope
that OTP's `erpc:call/4` unwraps as the call's return value.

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
- `handler_fn: Fn(ErpcCall) -> Term + Send + Sync + 'static` -- the
  consumer's call handler. Receives a decoded `ErpcCall { ref_, module,
  function, args, from }`; returns the result `Term` on success. Panics
  inside the handler are caught (`catch_unwind` with `AssertUnwindSafe`) and
  translated to the OTP `{Ref, error, erpc_panic, [{M, F, A, []}]}` exit
  shape (the single synthetic stack frame OTP's `trim_stack/4` guarantees;
  never an empty stack).
- Thread pool: `worker_threads` worker threads (clamped to `>= 1`) share a
  `crossbeam-channel` work queue (`Mutex<Receiver<WorkItem>>` for racing-
  free pulls). Pool sizes are immutable post-build; the pool tears down when
  the host is dropped.
- `ErpcHost::handle_event<S: NodeSubstrate>(&mut S, SubstrateEvent) -> Result<Vec<ErpcEvent>, ErpcHostError<S::Error>>`
  -- the substrate-neutral entry point (a foreign driver / a BYO-substrate runtime calls this).
  On a `SubstrateEvent::SpawnRequest`:
  - Accepts only `erpc:execute_call/4` (decoding `[Ref, M, F, ArgList]` from
    the request args); a non-erpc MFA or malformed args is refused via
    `reply_spawn_request(&request.ref_, &request.from,
    SpawnResponse::refused_system_limit())`
    (the `&request.from` requester is OTP's `DOP_SPAWN_REPLY` `To`).
  - Else allocates `substrate.local_pid()`, enqueues the work to the pool
    FIRST, and only then replies `SpawnResponse::accepted(pid)`. If the pool
    is shut down the enqueue fails, so it replies `Refused` instead (the erpc
    caller fails fast via `{spawn_reply, ReqId, error, Reason}` rather than
    monitoring a process that never emits a DOWN) and surfaces
    `ErpcEvent::PoolShutdown`.
  - There is no shared pending map: the decode + decide + reply all happen in
    one place (the event model removed the `Arc<Mutex<SharedState>>` the old
    synchronous handler shared with the drive loop).
- `ErpcHost::handle_node_events(&[NodeEvent], &mut Node) -> Result<Vec<ErpcEvent>, ErpcHostError<NodeError>>`
  -- the concrete blocking convenience: bridges each `NodeEvent::SpawnRequest`
  into a `SubstrateEvent::SpawnRequest` and threads it through `handle_event`.
- `ErpcHost::drain_results<S: NodeSubstrate>(&mut S) -> Result<usize, ErpcHostError<S::Error>>` --
  drains completed `(pid, result_term)` pairs from the results channel and
  delivers each via `substrate.exit(pid, result_term)`. Returns the count.
- Result envelope construction:
  - Success: `{Ref, return, ReturnValue}` via `build_return_term`.
  - Panic: `{Ref, error, erpc_panic, [{M, F, A, []}]}` via
    `build_error_term`, where `[{M, F, A, []}]` is the single synthetic stack
    frame OTP's `trim_stack/4` collapses the `erpc:execute_call` cut frame to
    (`erpc.erl` lines 1322-1331; the minimum is one frame, never `[]`).
    Producing a real Rust backtrace inside that frame is deferred (see Out of
    scope).
- `ErpcCall` (public struct): the decoded erpc payload. Fields documented
  inline; `ref_` is the erpc correlation reference embedded in the exit-
  reason tuple, distinct from the spawn-request `Ref` (which is the monitor
  ref OTP's `erpc:call` waits on).
- `ErpcEvent::PoolShutdown` -- surfaced when the work-send channel is
  closed (worker threads gone).
- `ErpcHostError<E>`: `Substrate(#[source] E)`. Generic over the substrate
  error (typed source preserved); `E = NodeError` on the concrete `Node`.
  Pool shutdown is surfaced as `ErpcEvent::PoolShutdown` (above), not an
  error variant.

### Out of scope

#### Out of domain

- **Built-in handler-registry / dispatch table**: the host is intentionally a
  single `Fn(ErpcCall) -> Term` dispatch. Consumers that want to route by MFA
  build their own dispatch inside the handler; the host does not impose a
  registry shape.
- **OTP `erpc_server`-style supervised lifecycle**: the host has no
  supervision tree; the consumer owns the lifecycle. Composes with
  `erly-supervisor-host-blocking` if the consumer wants OTP-style supervision
  around the worker pool.
- **Thread ownership of the drive loop**: the host owns the thread pool (an
  internal implementation detail) but does not own the drive loop that calls
  `handle_node_events` / `drain_results`; consumers drive from their
  `Node::poll` loop on the node's owning thread.

#### Deferred (with engineering reason)

- **Reply-mode flags (`no_reply`, `error_only`)**: `erpc:cast` and the
  `error_only` mode (return value suppressed, exit signal only on failure)
  require decoding additional spawn-opts and branching the reply path.
  Trigger: a consumer using `erpc:cast` or `erpc:multicall` with mode flags.
- **`noconnection` handling**: when the requesting peer disconnects before the
  work completes, the `Node::exit` call fails. The current behaviour returns
  the error from `drain_results`; OTP cleans up silently. Adding silent
  drop-on-disconnect is mechanical but requires deciding whether the consumer
  wants observability. Trigger: a consumer that needs the OTP-faithful silent
  cleanup behaviour for partition-tolerant workloads.
- **`spawn_request_abandon` (OTP 26+)**: OTP 26 added a cancellation message
  to the spawn-request protocol that lets the caller withdraw an in-flight
  request. Implementing this requires the node to surface
  `spawn_request_abandon` messages and the host to drop the corresponding
  `PendingEntry` (cancelling the queued work). Trigger: a consumer using
  `spawn_request_abandon` for cancellation-aware erpc.
- **Real Rust stack traces in the error envelope**: the inner `[]` of the
  single synthetic frame in `{Ref, error, erpc_panic, [{M, F, A, []}]}` is
  the OTP stack-trace slot. The crate fills the one synthetic frame OTP's
  `trim_stack/4` guarantees, but does not walk the Rust panic into
  Erlang-shape frames. Producing those requires either a frame-walking
  dependency or a textual fallback (e.g., a list of `{rust_frame, "..."}`
  tuples). Trigger: a consumer that needs panic-site visibility in
  cross-language erpc.
- **`throw` and `exit` exit shapes**: OTP's `execute_call/4` builds
  `{Ref, throw, Reason}` and `{Ref, exit, Reason}` when the handler throws or
  exits. Rust has no direct equivalent; mapping a `Result::Err` to `throw`
  would require a richer handler signature (returning `Result<Term, ErpcError>`
  where `ErpcError` encodes the throw/exit/error trichotomy). Trigger: a
  consumer that needs to surface non-panic structured failures on the wire.
- **Pool-death observability**: if all worker threads exit unexpectedly (panic
  + unwind or OS thread failure) the pool's `work_tx` sender becomes
  disconnected; subsequent `work_tx.send` returns `Err`, which the host
  surfaces as `ErpcEvent::PoolShutdown`. However the host has no proactive
  health signal: it never joins or polls the worker `JoinHandle`s, so a pool
  collapse is only observable the next time a work item arrives (at
  `handle_node_events` time). A consumer that needs a closed / health signal
  before the next inbound request would require either background `JoinHandle`
  monitoring (its own task / thread) or a watchdog channel that the workers
  ping. The `JoinHandle`-monitor shape is straightforward but the right
  deployment (separate task vs consumer-threaded) depends on the consumer's
  drive-loop topology. Trigger: a consumer that needs to detect and recover
  from pool collapse between incoming requests.
---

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
- `ErpcCall`, `ErpcEvent::PoolShutdown`, `ErpcHostError<E>` public types.
- Result-envelope construction for `return` and `error`/`erpc_panic` shapes
  verified against `erpc.erl` lines 1260-1278 (the four exit-reason shapes)
  and `erpc.erl` lines 1322-1331 (single synthetic frame).
- 9 unit tests in `tests/dispatch.rs` over `StubSubstrate` (no concrete-Node
  dependency).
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
  match the consumer's CPU budget.
- Deferred benchmarks per ADR 0015.

---

## Test strategy

ADR-0036 oracle posture: **Owns**. The `{Ref, return | error | erpc_panic, ...}`
exit-reason envelope is built by this host, not by a codec sibling. The live
differential in `tests/realotp.rs` -- a real OTP-issued `erpc:call/4` calling
through the substrate-generic `ErpcHost` and the OTP caller observing the
handler return value via the spawned pid's `'DOWN'` reason -- IS the oracle.
It pins the wire shape against a real OTP peer. This is the same "Owns"
posture as `erly-pg-host-core`'s `tests/oracle.rs`. See ADR 0036 for the
host-crate oracle-carve-out framing and the exemplar table.

Interim pinning (cross-substrate state-machine tests per ADR 0036 criterion
3a/3c):

- `tests/dispatch.rs` -- 9 unit tests over the foreign `StubSubstrate`
  (no concrete-Node dependency in tests).
- `tests/realotp.rs` -- live OTP differential; self-skips without a BEAM
  toolchain (OtpFixture discipline, never `#[ignore]`).

---

## Open questions

- **Benchmarks** (deferred per ADR 0015): trigger is profiling showing host
  dispatch on a measured-hot path. Not a v0.1 blocker.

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
reply mechanism was cut from the seam -- no consumer needed it once replies come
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
than aborting `handle_event`; the consumer's drive loop must decide
whether to tear down the host.

### `is_loaded` / `get_object_code` are not erpc

This crate handles `erpc:execute_call/4` only. The `code_server` query
paths live in `erly-code-host-blocking`.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `erly-node-substrate` | 6 | The seam: `NodeSubstrate`, `SubstrateEvent::SpawnRequest`, spawn value types |
| `erly-node-blocking` | 7 | Concrete blocking driver: `NodeEvent::SpawnRequest` bridge for `handle_node_events` |
| `erly-symbols` | 1 | `Atom`, `NodeName`, `Ref`, `Pid` |
| `erly-etf` | 2 | `Term` (args decoding, exit-reason construction) |
| `thiserror` | -- | error derive |
| `crossbeam-channel` | -- | bounded work / results channels |

Dev: `erly-epmd-blocking` (for `NodeConfig` construction in tests),
`erly-node-substrate-conformance` (foreign `StubSubstrate` for the generic-path
tests), `erly-otp-harness` (realotp differential).

---

## Test coverage

`tests/dispatch.rs` -- 9 unit tests, driving the generic `handle_event` over the
foreign `StubSubstrate` (which records each `reply_spawn_request`):

- `non_erpc_mfa_is_refused`, `wrong_arity_is_refused`, `wrong_module_is_refused`,
  `malformed_args_list_is_refused` -- each yields a `Refused` reply recorded by
  the stub.
- `erpc_execute_call_is_accepted` -- a valid `erpc:execute_call/4` yields an
  `Accepted` reply.
- `erpc_request_dispatches_and_drains` -- end-to-end over the stub: accept ->
  pool dispatch -> `drain_results` delivers one result.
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

**Inline decoder tests** (`src/host.rs`, 5 tests): exercise
`decode_erpc_call` -- the private decoder that validates the
`[Ref, M, F, ArgList]` argument structure of an incoming
`SPAWN_REQUEST` -- directly, distinct from the dispatch-level coverage
in `tests/dispatch.rs`:

- `non_erpc_mfa_refuses_with_system_limit`: a non-erpc MFA returns
  `RefusedReason::WrongMfa`.
- `valid_erpc_request_decodes_ok`: a well-formed request round-trips.
- `arg_list_wrong_length_refuses_with_argument_list_decode_failure`:
  wrong arg-list length is rejected.
- `non_list_args_refuses_with_argument_list_decode_failure`: non-list
  args are rejected.
- `non_ref_first_element_refuses_with_argument_list_decode_failure`:
  first element not a ref is rejected.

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
