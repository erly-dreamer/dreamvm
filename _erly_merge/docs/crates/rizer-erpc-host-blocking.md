# rizer-erpc-host-blocking

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-blocking` at layer 7; ADR 0031)

**Purpose:** Local `erpc` participant hosted by `rizer-node-blocking`. An
`ErpcHost` intercepts inbound `SPAWN_REQUEST` dist messages whose MFA is
`erpc:execute_call/4`, dispatches the call to a consumer-supplied handler on
a crossbeam-channel-backed thread pool, allocates a local pid for the
spawned process, replies with `SPAWN_REPLY` carrying that pid, and delivers
the result via `Node::exit(pid, {Ref, return | error, ...})` -- the
monitor-down envelope that OTP's `erpc:call/4` unwraps as the call's return
value.

**Peer-OTP range:** OTP 23+. `erpc` requires `DFLAG_SPAWN` (introduced in
OTP 23). The four exit-reason shapes (`return`, `throw`, `exit`, `error`)
are documented at `erpc.erl::execute_call/4` lines 1260-1278 and have been
stable across the supported range.

---

## Scope

### In scope

- `ErpcHost::build(reply_handle, handler_fn, worker_threads) -> (Box<dyn SpawnHandler>, Self)`
  -- constructs the host and the `SpawnHandler` to install in
  `NodeConfig::spawn_handler` before starting the node. The returned
  `Box<dyn SpawnHandler>` is `Send + Sync` so the node may invoke it from
  any thread.
- `handler_fn: Fn(ErpcCall) -> Term + Send + Sync + 'static` -- the
  consumer's call handler. Receives a decoded `ErpcCall { ref_, module,
  function, args, from }`; returns the result `Term` on success. Panics
  inside the handler are caught (`catch_unwind` with `AssertUnwindSafe`) and
  translated to the OTP `{Ref, error, erpc_panic, []}` exit shape.
- Thread pool: `worker_threads` worker threads (clamped to `>= 1`) share a
  `crossbeam-channel` work queue (`Mutex<Receiver<WorkItem>>` for racing-
  free pulls). Pool sizes are immutable post-build; the pool tears down when
  the host is dropped.
- `ErpcSpawnHandler` (internal, installed via `NodeConfig::spawn_handler`):
  - Accepts only `erpc:execute_call/4`; all other MFAs are refused via
    `SpawnDecision::Reply(SpawnResponse::default_refused())`.
  - Decodes `[Ref, M, F, ArgList]` from `SpawnRequest::args`; malformed args
    yield a refused reply.
  - Inserts a `PendingEntry { handle, call, reply_handle }` into shared state
    keyed by the erpc correlation ref, then returns `SpawnDecision::Defer`
    with a sentinel handle (no `reply_queue` -- the sentinel's drop guard
    does not fire a spurious refused; the real reply is sent from the drive
    loop after pid allocation).
- `ErpcHost::handle_node_events(&[NodeEvent], &mut Node) -> Result<Vec<ErpcEvent>, ErpcHostError>`
  -- for each `NodeEvent::SpawnRequestDeferred { ref_, .. }` matching the
  pending map: allocates `node.local_pid()`, sends
  `SpawnResponse::Accepted { pid }` via `NodeReplyHandle::reply_spawn_request`,
  dispatches the work to the pool. If the pool is shut down, surfaces
  `ErpcEvent::PoolShutdown` to the caller (rather than a hard error -- the
  drive loop must continue draining other events).
- `ErpcHost::drain_results(&mut Node) -> Result<usize, ErpcHostError>` --
  drains completed `(pid, result_term)` pairs from the results channel and
  delivers each via `Node::exit(pid, result_term)`. Returns the count.
- Result envelope construction:
  - Success: `{Ref, return, ReturnValue}` via `build_return_term`.
  - Panic: `{Ref, error, erpc_panic, []}` via `build_error_term`. The
    `[]` (empty list) is the stack-trace slot; producing a real Rust
    backtrace is deferred (see Out of scope).
- `ErpcCall` (public struct): the decoded erpc payload. Fields documented
  inline; `ref_` is the erpc correlation reference embedded in the exit-
  reason tuple, distinct from the spawn-request `Ref` (which is the monitor
  ref OTP's `erpc:call` waits on).
- `ErpcEvent::PoolShutdown` -- surfaced when the work-send channel is
  closed (worker threads gone).
- `ErpcHostError`: `Node(NodeError)`, `PoolShutdown`,
  `UnexpectedMfa { module, function, arity }`.

### Out of scope

- **Alias-reply pattern (OTP 24+)** (deferred-with-engineering-reason): OTP
  24 added the `{alias, MRef}` reply tag for `erpc:call` to avoid the
  process-spawn cost. Implementing this requires the node to support
  alias-tagged sends and the caller-side `erpc:call` flag negotiation. The
  current spawn-and-exit path is wire-compatible with OTP 23-26 callers
  that have not opted into aliases. Trigger: a consumer that needs alias-
  reply performance for high-throughput erpc workloads.
- **Reply-mode flags (`no_reply`, `error_only`)** (deferred-with-engineering-
  reason): `erpc:cast` and the `error_only` mode (return value suppressed,
  exit signal only on failure) require decoding additional spawn-opts and
  branching the reply path. Trigger: a consumer using `erpc:cast` or
  `erpc:multicall` with mode flags.
- **`noconnection` handling** (deferred-with-engineering-reason): when the
  requesting peer disconnects before the work completes, the `Node::exit`
  call fails. The current behaviour returns the error from
  `drain_results`; OTP cleans up silently. Adding silent drop-on-
  disconnect is mechanical but requires deciding whether the consumer wants
  observability. Trigger: a consumer that needs the OTP-faithful silent
  cleanup behaviour for partition-tolerant workloads.
- **`spawn_request_abandon` (OTP 26+)** (deferred-with-engineering-reason):
  OTP 26 added a cancellation message to the spawn-request protocol that
  lets the caller withdraw an in-flight request. Implementing this
  requires the node to surface `spawn_request_abandon` messages and the
  host to drop the corresponding `PendingEntry` (cancelling the queued
  work). Trigger: a consumer using `spawn_request_abandon` for
  cancellation-aware erpc.
- **Real Rust stack traces in the error envelope** (deferred-with-
  engineering-reason): the `[]` slot in `{Ref, error, erpc_panic, []}` is
  the OTP stack-trace slot. Producing an Erlang-shape stack trace from a
  Rust panic requires either a frame-walking dependency or a textual
  fallback (e.g., a list of `{rust_frame, "..."}` tuples). Trigger: a
  consumer that needs panic-site visibility in cross-language erpc.
- **`throw` and `exit` exit shapes** (deferred-with-engineering-reason):
  OTP's `execute_call/4` builds `{Ref, throw, Reason}` and `{Ref, exit,
  Reason}` when the handler throws or exits. Rust has no direct
  equivalent; mapping a `Result::Err` to `throw` would require a richer
  handler signature (returning `Result<Term, ErpcError>` where `ErpcError`
  encodes the throw/exit/error trichotomy). Trigger: a consumer that needs
  to surface non-panic structured failures on the wire.
- **Built-in handler-registry / dispatch table** (out-of-domain): the host
  is intentionally a single `Fn(ErpcCall) -> Term` dispatch. Consumers
  that want to route by MFA build their own dispatch inside the handler;
  the host does not impose a registry shape.
- **OTP `erpc_server`-style supervised lifecycle** (out-of-domain): the host
  has no supervision tree; the consumer owns the lifecycle. Composes with
  `rizer-supervisor-host-blocking` if the consumer wants OTP-style
  supervision around the worker pool.
- **Thread ownership of the drive loop** (out-of-domain): the host owns the
  thread pool (an internal implementation detail) but does not own the
  drive loop that calls `handle_node_events` / `drain_results`; consumers
  drive from their `Node::poll` loop on the node's owning thread.

---

## Design notes

### Sentinel-handle pattern for deferred replies

The `SpawnDecision::Defer` API requires a `SpawnRequestHandle`. The
`SpawnRequestHandle` returned by the spawn handler is dropped immediately
(the node's deferred-reply machinery only needs the handle long enough to
record the deferral). To avoid the drop guard sending a spurious
`SpawnResponse::default_refused()`, the handler constructs a sentinel
handle with no `reply_queue` injected. The real reply (with the allocated
pid) is sent from the drive loop via the stored `reply_handle.clone()`
once `NodeEvent::SpawnRequestDeferred` arrives.

### Shared state shape

`SharedState { pending: HashMap<Ref, PendingEntry>, results_tx: Sender<...> }`
is wrapped in `Arc<Mutex<...>>` so the `Send + Sync` spawn handler can
mutate it from the node's signal thread. The `pending` map is keyed by
the erpc correlation ref (not the spawn request's own ref) because the
drive loop matches against `SpawnRequestDeferred::ref_` -- which carries
the erpc correlation ref forward.

### Pool send is fallible

If all worker threads have exited (the pool was dropped), `work_tx.send`
returns `Err`. The host surfaces this as `ErpcEvent::PoolShutdown` rather
than aborting `handle_node_events`; the consumer's drive loop must decide
whether to tear down the host.

### `is_loaded` / `get_object_code` are not erpc

This crate handles `erpc:execute_call/4` only. The `code_server` query
paths live in `rizer-code-host-blocking`.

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

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `rizer-node-blocking` | 7 | Node substrate: spawn handler, deferred reply, exit signal |
| `rizer-symbols` | 1 | `Atom`, `NodeName`, `Ref`, `Pid` |
| `rizer-etf` | 2 | `Term` (args decoding, exit-reason construction) |
| `thiserror` | -- | error derive |
| `crossbeam-channel` | -- | bounded work / results channels |

Dev: `rizer-etf` (already in deps), `rizer-epmd-blocking` (for `NodeConfig`
construction in tests).

---

## Test coverage

`tests/spawn_handler.rs` -- 7 unit tests:

- `non_erpc_mfa_is_refused` -- handler rejects non-erpc MFAs with
  `SpawnDecision::Reply(default_refused())`.
- `erpc_execute_call_is_deferred` -- valid `erpc:execute_call/4` returns
  `SpawnDecision::Defer` and populates the pending map.
- `wrong_arity_is_refused` -- `erpc:execute_call/3` rejected.
- `wrong_module_is_refused` -- `rpc:execute_call/4` rejected.
- `erpc_call_decodes_module_function_args` -- `[Ref, M, F, ArgList]`
  decoded into the `ErpcCall` fields.
- `malformed_args_list_is_refused` -- non-list / wrong-length args
  rejected.
- `handle_node_events_dispatches_pending_erpc_request` -- end-to-end:
  `SpawnRequestDeferred` event leads to pid allocation, `Accepted` reply,
  pool dispatch, result drain, `Node::exit` delivery.

Live differential testing against a real OTP `erpc:call/4` caller is
provided through composition with `rizer-otp-harness` in higher-level
integration tests.
