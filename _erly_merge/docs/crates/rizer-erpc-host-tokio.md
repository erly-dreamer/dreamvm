# rizer-erpc-host-tokio

**Status:** anticipated (Wave 8 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Local `erpc` participant hosted by `rizer-node-tokio`. Async
sibling of `rizer-erpc-host-blocking`. An `ErpcHost` intercepts inbound
`SPAWN_REQUEST` dist messages whose MFA is `erpc:execute_call/4` and is
designed to dispatch each call to a consumer-supplied async handler on a
tokio task, replying with `SPAWN_REPLY { Accepted { pid } }` and delivering
the result via `Node::exit(pid, {Ref, return | error, ...})`.

**Mode A only:** `rizer-node-tokio` at v0.1 ships Mode A (initiator-only).
Inbound `SPAWN_REQUEST` messages do not arrive at the tokio node yet, so
the spawn handler installed here only ever sees test-injected requests.
The handler decodes them, populates the pending map, and returns
`SpawnDecision::Reply(default_refused())` (the Mode A no-op reply path).
The full deferred dispatch / Accepted-reply / result-drain pattern lands
when Mode B/C arrives in `rizer-node-tokio`; the public surface and shared-
state shape are sized for that future today.

**Peer-OTP range:** OTP 23+. See `docs/crates/rizer-erpc-host-blocking.md`
for the protocol contract.

---

## Scope

### In scope

- `ErpcHost::build(handler_fn) -> (Box<dyn SpawnHandler>, Self)` --
  constructs the host and the `SpawnHandler` to install in
  `NodeConfig::spawn_handler`. The handler closure has signature
  `Fn(ErpcCall) -> Future<Output = Term> + Send + Sync + 'static`; the
  future itself must be `Send + 'static` so it can run on a tokio task.
- `ErpcSpawnHandler` (internal):
  - Accepts only `erpc:execute_call/4`; non-erpc MFAs refused via
    `SpawnDecision::Reply(SpawnResponse::default_refused())`.
  - Decodes `[Ref, M, F, ArgList]`; malformed args refused.
  - Populates `SharedState::pending` keyed by the erpc correlation ref so
    the Mode B/C wiring can pivot to `SpawnDecision::Defer` without
    breaking consumers.
  - At v0.1 returns `SpawnDecision::Reply(default_refused())` (Mode A
    placeholder).
- `ErpcHost::handle_node_events(&[NodeEvent], &Node) -> Result<Vec<ErpcEvent>, ErpcHostError>`
  (async) -- no-op at v0.1 (Mode A surfaces no `SpawnRequested` events);
  present for drive-loop symmetry and Mode B/C readiness.
- `ErpcHost::drain_results(&Node) -> Result<usize, ErpcHostError>` (async)
  -- no-op at v0.1; returns 0. Present for drive-loop symmetry.
- `ErpcCall` (public struct): identical shape to the blocking sibling's
  type -- `ref_`, `module`, `function`, `args`, `from`.
- `ErpcEvent::RuntimeShutdown` -- equivalent of the blocking sibling's
  `PoolShutdown`, sized for tokio's runtime-shutdown failure mode.
- `ErpcHostError`: `Node(NodeError)`, `PoolShutdown` (named for
  consistency with the blocking sibling; surfaces a tokio-runtime-down
  shape), `UnexpectedMfa { module, function, arity }`.

### Out of scope

Same axes as `rizer-erpc-host-blocking`, with the Mode A note below:

- **Inbound `SPAWN_REQUEST` from remote peers** (deferred-with-engineering-
  reason): `rizer-node-tokio` at v0.1 is Mode A; remote-peer spawn requests
  do not flow. When Mode B/C lands, the host will:
  1. Pivot the handler from `Reply(default_refused())` to `Defer(handle)`
     (mirroring the blocking sibling's sentinel-handle pattern).
  2. Use `NodeReplyHandle::reply_spawn_request` to send `Accepted { pid }`
     from the drive loop.
  3. Spawn the handler future on a tokio task; on completion push
     `(pid, result_term)` into the mpsc results channel.
  4. Wire `handle_node_events` and `drain_results` to the real paths.
  The shared-state shape (`PendingEntry`, mpsc results channel) is
  pre-built for this pivot. Trigger: Mode B/C in `rizer-node-tokio`.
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

---

## Design notes

### Mode A scaffolding

The Mode A handler walks the same decode path as the blocking sibling and
populates the pending map; only the `SpawnDecision` return value differs
(`Reply(default_refused())` instead of `Defer`). This keeps the dead-code
warnings localised (the `PendingEntry` fields and `results_tx` are
`#[allow(dead_code)]` until Mode B/C lands) and lets the test suite exercise
the decode and refuse-on-malformed paths today.

### Public surface mirrors the blocking sibling

`ErpcHost::build`, `handle_node_events`, `drain_results`, `ErpcCall`,
`ErpcEvent`, `ErpcHostError` all match the blocking sibling's shape
(adapted for `async fn`). When Mode B/C lands, the bodies fill in; the
signatures do not change.

### Async handler signature

`F: Fn(ErpcCall) -> Fut + Send + Sync + 'static` with
`Fut: Future<Output = Term> + Send + 'static`. This lets the consumer hold
async state (e.g., a tokio mutex on a shared dispatch table, an async
database client) without bouncing off the dispatch thread. The future is
captured for Mode B/C dispatch; at v0.1 it is stored but not invoked.

---

## Performance budget

Same as the blocking sibling: moderate request rate, dispatch dominated by
user code. At v0.1 (Mode A), there is no dispatch path. Deferred benchmarks
per ADR 0015.

---

## Dependencies

| Crate | Layer | Role |
|-------|-------|------|
| `rizer-node-tokio` | 7 | Async node substrate: spawn handler, deferred reply (future), exit signal |
| `rizer-symbols` | 1 | `Atom`, `Ref`, `Pid` |
| `rizer-etf` | 2 | `Term` (args decoding, exit-reason construction) |
| `thiserror` | -- | error derive |
| `tokio` | -- | `sync`, `rt`, `macros`; `mpsc::unbounded_channel` for results |

Dev: `tokio` (`rt-multi-thread`, `macros`) for `#[tokio::test]`.

---

## Test coverage

`tests/spawn_handler.rs` -- 5 unit tests:

- `non_erpc_mfa_is_refused` -- handler rejects non-erpc MFAs.
- `erpc_execute_call_is_refused_at_mode_a` -- valid `erpc:execute_call/4`
  is decoded, populates the pending map, but returns
  `SpawnDecision::Reply(default_refused())` per the Mode A note. This test
  will be updated to `..._is_deferred` when Mode B/C lands and the
  decision pivots to `Defer`.
- `wrong_arity_is_refused` -- arity mismatch rejected.
- `handle_node_events_is_noop_at_mode_a` -- async no-op returns empty
  event list.
- `drain_results_is_noop_at_mode_a` -- async no-op returns 0.

Live differential testing against a real OTP `erpc:call/4` caller arrives
once Mode B/C lands; the test plan composes with `rizer-otp-harness` and
mirrors the blocking sibling's integration-test shape.
