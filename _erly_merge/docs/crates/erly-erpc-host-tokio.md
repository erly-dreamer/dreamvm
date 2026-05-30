# erly-erpc-host-tokio

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-tokio` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-tokio` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit (already-built crate).** This host already landed bound to a
> concrete Node. It is one of the already-built hosts ADR 0034 names for
> re-targeting onto `NodeSubstrate` as part of the Wave-5-prerequisite
> seam work; the re-target is mechanical (lift the `&Node` calls onto
> `&mut impl NodeSubstrate`) and must land before the `ready` flip.

**Purpose:** Local `erpc` participant hosted by `erly-node-tokio`. Async
sibling of `erly-erpc-host-blocking`. An `ErpcHost` intercepts inbound
`SPAWN_REQUEST` messages whose MFA is `erpc:execute_call/4`, dispatches the
call to a consumer-supplied async handler on a tokio task, allocates a local
pid for the spawned process, replies with `SPAWN_REPLY` carrying that pid,
and delivers the result via `Node::exit(pid, {Ref, return, Result})`.

**Peer-OTP range:** OTP 23+. See `docs/crates/erly-erpc-host-blocking.md`
for the protocol contract.

## Scope

### In scope

- `ErpcHost::build(handler_fn) -> (Box<dyn SpawnHandler>, Self)`:
  constructs the host and the `SpawnHandler` to install in
  `NodeConfig::spawn_handler`. The handler closure has signature
  `Fn(ErpcCall) -> Future<Output = Term> + Send + Sync + 'static`; the
  future itself must be `Send + 'static` so it can run on a tokio task.
- `ErpcSpawnHandler` (internal):
  - Accepts only `erpc:execute_call/4`; non-erpc MFAs refused via
    `SpawnDecision::Reply(SpawnResponse::default_refused())`.
  - Decodes `[Ref, M, F, ArgList]`; malformed args refused.
  - Populates `SharedState::pending` keyed by the spawn request ref emitted
    on `NodeEvent::SpawnRequestDeferred`.
  - Returns `SpawnDecision::Defer` with a sentinel handle, matching the
    blocking sibling's drive-loop pattern.
- `ErpcHost::handle_node_events(&[NodeEvent], &Node) -> Result<Vec<ErpcEvent>, ErpcHostError>`
  (async): for each matching `SpawnRequestDeferred`, allocates a local pid,
  sends `SpawnResponse::Accepted { pid }` through `NodeReplyHandle`, and
  spawns the handler future on a tokio task.
- `ErpcHost::drain_results(&Node) -> Result<usize, ErpcHostError>` (async):
  drains completed `(pid, result_term)` pairs and delivers each through
  `Node::exit`.
- Panic translation: handler closure and future panics are caught and
  translated to the OTP `{Ref, error, erpc_panic, []}` exit shape, matching
  the blocking sibling's contract.
- `ErpcCall` (public struct): identical shape to the blocking sibling's
  type: `ref_`, `module`, `function`, `args`, `from`.
- `ErpcEvent::RuntimeShutdown`: equivalent of the blocking sibling's
  `PoolShutdown`, sized for tokio's runtime-shutdown failure mode.
- `ErpcHostError`: `Node(NodeError)`, `RuntimeShutdown`.

### Out of scope

Same axes as `erly-erpc-host-blocking`:
- **Alias-reply pattern (OTP 24+)** (deferred-with-engineering-reason; same
  as blocking sibling).
- **Reply-mode flags (`no_reply`, `error_only`)** (deferred-with-engineering-
  reason; same as blocking sibling).
- **`noconnection` handling** (deferred-with-engineering-reason; same as
  blocking sibling).
- **`spawn_request_abandon` (OTP 26+)** (deferred-with-engineering-reason;
  same as blocking sibling).
- **Real Rust stack traces in the error envelope** (deferred-with-
  engineering-reason; same as blocking sibling).
- **`throw` and `exit` exit shapes** (deferred-with-engineering-reason;
  same as blocking sibling).
- **Built-in handler-registry / dispatch table** (out-of-domain; same as
  blocking sibling).
- **OTP `erpc_server`-style supervised lifecycle** (out-of-domain; same as
  blocking sibling).
- **Task ownership of the drive loop** (out-of-domain; consumers drive
  from their async loop).

## Design notes

### Deferred-spawn flow

The handler walks the same decode path as the blocking sibling and
populates the pending map keyed by the spawn request ref. It returns
`SpawnDecision::Defer` with a sentinel handle. The node emits
`SpawnRequestDeferred`; `handle_node_events` removes the matching pending
entry, allocates a local pid, sends `Accepted`, and spawns the consumer
future. Completed futures send `(pid, result_term)` to the results channel;
`drain_results` turns those into `Node::exit(pid, result_term)`.

### Public surface mirrors the blocking sibling

`ErpcHost::build`, `handle_node_events`, `drain_results`, `ErpcCall`,
`ErpcEvent`, `ErpcHostError` all match the blocking sibling's shape
(adapted for `async fn`).

### Async handler signature

`F: Fn(ErpcCall) -> Fut + Send + Sync + 'static` with
`Fut: Future<Output = Term> + Send + 'static`. This lets the consumer hold
async state (e.g., a tokio mutex on a shared dispatch table, an async
database client) without bouncing off a dispatch thread.

## Performance budget

Same as the blocking sibling: moderate request rate, dispatch dominated by
user code. Deferred benchmarks per ADR 0015.

## Dependencies

- `erly-node-tokio` (layer 7): async node substrate, spawn handler,
  deferred reply, exit signal.
- `erly-symbols` (layer 1): `Atom`, `Ref`, `Pid`.
- `erly-etf` (layer 2): `Term` for args decoding and exit-reason
  construction.
- `thiserror`: error derive.
- `tokio`: `sync`, `rt`, `macros`; `mpsc::unbounded_channel` for results.

Dev: `tokio` (`rt-multi-thread`, `macros`) for `#[tokio::test]`.

## Test coverage

`tests/spawn_handler.rs` covers handler filtering, deferred dispatch, result
draining, and panic translation:

- `non_erpc_mfa_is_refused`: handler rejects non-erpc MFAs.
- `erpc_execute_call_is_deferred`: valid `erpc:execute_call/4`
  is decoded, populates the pending map, and returns `SpawnDecision::Defer`.
- `wrong_arity_is_refused`: arity mismatch rejected.
- `handle_node_events_dispatches_pending_erpc_request`: deferred event
  sends `Accepted`, spawns the handler future, and drains the result.
- `panicking_handler_still_drains_error_result`: panic translation still
  yields a completed result for `drain_results`.
- `panicking_handler_closure_still_drains_error_result`: synchronous panic
  translation also yields a completed result for `drain_results`.
- `drain_results_is_noop_when_empty`: empty result channel returns 0.

`tests/realotp.rs` covers a real OTP `erpc:call/4` caller reaching a visible
tokio node and receiving the async handler result.
