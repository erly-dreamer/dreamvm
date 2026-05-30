# erly-erpc-host-blocking

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit -- NOT mechanical; design settled, implementation queued.** Unlike
> the four hosts retrofitted before it (genserver / supervisor / pg / global),
> this host is coupled to the entire inbound `SPAWN_REQUEST` subsystem, none of
> which is on the seam: a synchronous `SpawnHandler` installed at `NodeConfig`
> time, `SpawnRequest` / `SpawnResponse` / `SpawnRequestHandle` /
> `SpawnDecision`, `NodeEvent::SpawnRequestDeferred`, and
> `NodeReplyHandle::reply_spawn_request`. Its `build()` returns a concrete
> `Box<dyn SpawnHandler>`. Making it substrate-generic requires a new
> spawn-request sub-protocol on the seam AND an architecture change to
> `erly-node-blocking` (synchronous-callback model -> event model). The settled
> design is in **"Substrate seam retrofit -- design"** below; it is a focused,
> ADR-worthy chunk, not a recipe-retrofit, and must land before the `ready`
> flip.

**Purpose:** Local `erpc` participant hosted by `erly-node-blocking`. An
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

- `ErpcHost::build(handler_fn, worker_threads) -> (Box<dyn SpawnHandler>, Self)`
  -- constructs the host and the `SpawnHandler` to install in
  `NodeConfig::spawn_handler` before starting the node. The returned
  `Box<dyn SpawnHandler>` is `Send + Sync` so the node may invoke it from
  any thread. No reply handle is threaded in: the `SPAWN_REPLY` is enqueued
  through the node's own reply handle in `handle_node_events` (which takes
  `&mut Node`). A handle minted before `Node::start` would target a
  throwaway queue the node never drains, silently dropping every `Accepted`
  reply.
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
- `ErpcSpawnHandler` (internal, installed via `NodeConfig::spawn_handler`):
  - Accepts only `erpc:execute_call/4`; all other MFAs are refused via
    `SpawnDecision::Reply(SpawnResponse::default_refused())`.
  - Decodes `[Ref, M, F, ArgList]` from `SpawnRequest::args`; malformed args
    yield a refused reply.
  - Inserts a `PendingEntry { handle, call }` into shared state keyed by the
    SPAWN_REQUEST's own ref (the `ReqId`, which is what
    `NodeEvent::SpawnRequestDeferred` carries) -- NOT the embedded erpc
    correlation ref (`Res`), which the drive loop never looks up by. Then
    returns `SpawnDecision::Defer` with a sentinel handle (no `reply_queue`
    -- the sentinel's drop guard does not fire a spurious refused; the real
    reply is sent from the drive loop after pid allocation).
- `ErpcHost::handle_node_events(&[NodeEvent], &mut Node) -> Result<Vec<ErpcEvent>, ErpcHostError>`
  -- for each `NodeEvent::SpawnRequestDeferred { ref_, .. }` matching the
  pending map: allocates `node.local_pid()`, enqueues the work to the pool
  FIRST, and only then sends `SpawnResponse::Accepted { pid }` via the node's
  own `NodeReplyHandle::reply_spawn_request`. If the pool is shut down the
  enqueue fails, so it sends `SpawnResponse::Refused` instead of `Accepted`
  (the erpc caller fails fast via `{spawn_reply, ReqId, error, Reason}`
  rather than monitoring a process that never emits a DOWN) and surfaces
  `ErpcEvent::PoolShutdown` to the caller so the drive loop continues
  draining other events.
- `ErpcHost::drain_results(&mut Node) -> Result<usize, ErpcHostError>` --
  drains completed `(pid, result_term)` pairs from the results channel and
  delivers each via `Node::exit(pid, result_term)`. Returns the count.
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
- `ErpcHostError`: `Node(NodeError)`, `PoolShutdown`.

### Out of scope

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
  engineering-reason): the inner `[]` of the single synthetic frame in
  `{Ref, error, erpc_panic, [{M, F, A, []}]}` is the OTP stack-trace slot.
  The crate fills the one synthetic frame OTP's `trim_stack/4` guarantees,
  but does not walk the Rust panic into Erlang-shape frames. Producing those
  requires either a frame-walking dependency or a textual fallback (e.g., a
  list of `{rust_frame, "..."}` tuples). Trigger: a consumer that needs
  panic-site visibility in cross-language erpc.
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
  `erly-supervisor-host-blocking` if the consumer wants OTP-style
  supervision around the worker pool.
- **Thread ownership of the drive loop** (out-of-domain): the host owns the
  thread pool (an internal implementation detail) but does not own the
  drive loop that calls `handle_node_events` / `drain_results`; consumers
  drive from their `Node::poll` loop on the node's owning thread.
- **Pool-death observability** (deferred-with-engineering-reason): if all
  worker threads exit unexpectedly (panic + unwind or OS thread failure) the
  pool's `work_tx` sender becomes disconnected; subsequent `work_tx.send`
  returns `Err`, which the host surfaces as `ErpcEvent::PoolShutdown`. However
  the host has no proactive health signal: it never joins or polls the worker
  `JoinHandle`s, so a pool collapse is only observable the next time a work
  item arrives (at `handle_node_events` time). A consumer that needs a
  closed / health signal before the next inbound request would require either
  background `JoinHandle` monitoring (its own task / thread) or a watchdog
  channel that the workers ping. The `JoinHandle`-monitor shape is
  straightforward but the right deployment (separate task vs consumer-threaded)
  depends on the consumer's drive-loop topology. *Trigger:* a consumer that
  needs to detect and recover from pool collapse between incoming requests.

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

---

## Substrate seam retrofit -- design (ADR 0034 follow-on)

**Status: design settled, implementation queued.** This is the load-bearing
analysis for the retrofit; it is not yet built.

### Why this host is different

The four hosts retrofitted before it call only coarse, already-present
`NodeSubstrate` ops (spawn / send / monitor / exit / register / reply) plus, at
most, two small additions (gen_server's `SysCall` + `terminate_local`; global's
`is_process_alive` + `is_local_pid`). erpc-host is coupled to an entire
**inbound sub-protocol** the seam does not model: the node receives a
`SPAWN_REQUEST`, calls a **synchronous** `SpawnHandler` (installed at
`NodeConfig` time) that returns `SpawnDecision::Reply | Defer`, then -- on defer
-- surfaces `NodeEvent::SpawnRequestDeferred` for the drive loop to reply via
`NodeReplyHandle::reply_spawn_request`. A foreign substrate (DREAM) has no
`NodeConfig::spawn_handler`, so a half-generic host (concrete install + generic
drive loop) would not actually serve DREAM. The whole inbound path must cross
the seam.

### Decision: event-based spawn-request seam

The inbound spawn request becomes a driver-fed event; the host handles it in its
event loop and replies via a substrate op. This unifies the awkward
synchronous-callback-plus-deferred-event split into one event-driven flow, and
is the only model that serves blocking + tokio + DREAM from one host
implementation.

**Seam additions (`erly-node-substrate`; additive -- only `erly-node-blocking`
implements the trait today, so no other impl breaks):**
- Lift the value types `SpawnMfa`, `SpawnOpts`, `SpawnRequest`, `SpawnResponse`
  from `erly-node-blocking` into `erly-node-substrate`, re-exported by
  `erly-node-blocking` (the `SendTarget` precedent, ADR 0034 Open Question 1).
  The install/reply machinery (`SpawnHandler`, `SpawnDecision`,
  `SpawnRequestHandle`, `DeferredReply`) does **not** lift -- it is node-internal.
- Add `SubstrateEvent::SpawnRequest { request: SpawnRequest }`.
- Add the trait op
  `reply_spawn_request(&mut self, request_ref: &Ref, response: SpawnResponse) -> Result<(), Self::Error>`,
  keyed by the request ref (the substrate owns the deferred-slot lookup; the
  host holds no `SpawnRequestHandle`).

**`erly-node-blocking` architecture change:** replace the synchronous
`SpawnHandler` install with the event model. The node auto-defers every inbound
`SPAWN_REQUEST`, stashes the `SpawnRequestHandle` keyed by `request.ref_`, and
surfaces `NodeEvent::SpawnRequest { request }` (bridged to
`SubstrateEvent::SpawnRequest`). `Node::reply_spawn_request(ref, response)` looks
up the stashed handle and replies. The drop-guard auto-refuse for un-replied
requests is preserved (un-replied at teardown -> `system_limit` refuse). The
public `SpawnHandler` / `SpawnDecision` trait+enum are **removed** -- pre-1.0,
erpc-host is the only real consumer (every other `spawn_handler` reference in
the workspace is `NodeConfig { spawn_handler: None, .. }`).

**erpc-host rewrite:** `build(handler_fn, worker_threads) -> Self` (no longer
returns a `Box<dyn SpawnHandler>`; nothing to install -- the host is now driven
purely by events). The decode+decide logic moves out of `ErpcSpawnHandler` into
`handle_event::<S: NodeSubstrate>(&mut S, SubstrateEvent::SpawnRequest)`: refuse
a non-`erpc:execute_call/4` MFA via `reply_spawn_request(ref, Refused)`, else
alloc a pid (`local_pid`), reply `Accepted { pid }`, and dispatch to the pool.
`drain_results(&mut S)` delivers via `substrate.exit`. `ErpcHostError<E>` goes
generic over the substrate error. The crossbeam worker pool is unchanged.

**Tokio reconciliation (separate future chunk):** `erly-node-tokio` does not
implement `NodeSubstrate` yet, and `erly-erpc-host-tokio` uses
`erly-node-tokio`'s own spawn API -- so this blocking retrofit does not touch
the tokio siblings. When `erly-node-tokio` implements `NodeSubstrate`, it adopts
the same event model.

**ADR:** the inbound-spawn-request-over-the-seam sub-protocol plus the
`SpawnHandler` -> event architecture change earn an ADR amendment (extend
ADR 0034, or a new ADR), recorded when the chunk is implemented.

**Scope estimate:** 4 value types lifted, 1 `SubstrateEvent` variant, 1 reply
op, an `erly-node-blocking` spawn-dispatch rewrite (remove `SpawnHandler`,
auto-defer + reply-by-ref), the erpc-host rewrite (~440 lines), and stub +
`cross_substrate` + `realotp` test updates. A focused multi-step chunk; do not
bundle with other work.

---

## Design notes

### Sentinel-handle pattern for deferred replies

The `SpawnDecision::Defer` API requires a `SpawnRequestHandle`. The
`SpawnRequestHandle` returned by the spawn handler is dropped immediately
(the node's deferred-reply machinery only needs the handle long enough to
record the deferral). To avoid the drop guard sending a spurious
`SpawnResponse::default_refused()`, the handler constructs a sentinel
handle with no `reply_queue` injected. The real reply (with the allocated
pid) is sent from the drive loop via the node's own `node.reply_handle()`
once `NodeEvent::SpawnRequestDeferred` arrives -- the node drains that
handle's queue in `Node::poll`, so the reply has to go through it (not a
handle captured at build time).

### Shared state shape

`SharedState { pending: HashMap<Ref, PendingEntry>, results_tx: Sender<...> }`
is wrapped in `Arc<Mutex<...>>` so the `Send + Sync` spawn handler can
mutate it from the node's signal thread. The `pending` map is keyed by the
SPAWN_REQUEST's own ref (the `ReqId`, = `request.ref_`), NOT the embedded
erpc correlation ref (`Res`, = `call.ref_`): the drive loop matches against
`SpawnRequestDeferred::ref_`, and the node sets that to `request.ref_`. The
correlation ref is kept inside `PendingEntry`'s `call` for building the
exit-reason term later.

### Pool send is fallible

If all worker threads have exited (the pool was dropped), `work_tx.send`
returns `Err`. The host surfaces this as `ErpcEvent::PoolShutdown` rather
than aborting `handle_node_events`; the consumer's drive loop must decide
whether to tear down the host.

### `is_loaded` / `get_object_code` are not erpc

This crate handles `erpc:execute_call/4` only. The `code_server` query
paths live in `erly-code-host-blocking`.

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
| `erly-node-blocking` | 7 | Node substrate: spawn handler, deferred reply, exit signal |
| `erly-symbols` | 1 | `Atom`, `NodeName`, `Ref`, `Pid` |
| `erly-etf` | 2 | `Term` (args decoding, exit-reason construction) |
| `thiserror` | -- | error derive |
| `crossbeam-channel` | -- | bounded work / results channels |

Dev: `erly-etf` (already in deps), `erly-epmd-blocking` (for `NodeConfig`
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
provided through composition with `erly-otp-harness` in higher-level
integration tests.
