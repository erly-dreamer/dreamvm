# erly-genserver-tokio

Status: ready
Release: v0.1
Layer: 8

Thin async bridge over `erly-genserver-core`. Wires the substrate-generic
gen_server model onto `erly-node-tokio`'s async runtime. The tokio sibling
of `erly-genserver-blocking`, at full behavioural parity.

**Layer:** 8 (depends on `erly-genserver-core` at layer 8 same-layer DAG,
`erly-node-tokio` at layer 7; ADR 0009, ADR 0031)

## What this crate is

Everything shared with the blocking sibling lives in `erly-genserver-core`
(reply enums, `Outcome`, `ApplyResult`, `GenServerError<E>`, `classify`,
mappers, `apply_outcome`). This crate contributes only the async-specific
pieces:

- **`AsyncGenServer` trait**: async methods (`init`, `handle_call`,
  `handle_cast`, `handle_info`, `handle_sys`, `terminate`) returning
  `impl Future + Send`. `handle_sys` has the same default-ignore
  implementation as `GenServer::handle_sys` in core. All reply enums
  come from core.
- **`spawn_genserver`**: async entry point; acquires a substrate guard,
  allocates a local pid via `NodeSubstrate::spawn_local_named`, calls
  `G::init`, and spawns the drive loop as a tokio task.
- **Internal async `dispatch_async`**: mirrors core's sync
  `dispatch_event` exactly, with `.await` on each callback. Consumes
  core's `classify` + mappers; routing logic is not duplicated.
- **`run_drive_loop`** (private): the async convenience driver, owned
  internally by `spawn_genserver`. Carries the receive-timeout leg: each
  mailbox event is threaded through core's `TimeoutTimer::intercept` before
  dispatch and the applied outcome's `ContinueTimeout` arms the next timer
  (`AsyncGenServer::init_timeout` supplies the init timeout). `erly-node-tokio`'s
  `Node` hosts no timer engine, so a timeout return panics loud at the arm;
  the leg is usable only on a timer-hosting substrate, matching the blocking
  sibling.
- **`handle_node_event`**: free-function driver helper; see below.

All other public items are re-exported from `erly-genserver-core`.

### Free-function driver helper

- `handle_node_event<G: AsyncGenServer>(&Node, state, NodeEvent) ->
  impl Future<Output = ApplyResult<G::State>>`: maps
  `NodeEvent::PeerConnected` to `SubstrateEvent::NodeUp` and
  `NodeEvent::PeerDisconnected` to `SubstrateEvent::NodeDown` (with the
  typed `NodeDownCause` lowered to its OTP `nodedown_reason` atom term),
  then calls `dispatch_async` + `apply_outcome`. All other `NodeEvent`
  variants are silently ignored (`ApplyResult::Continue`). Drive from the
  `select!` loop alongside the mailbox drain. Symmetric with the blocking
  sibling's `handle_node_event`
  (see `docs/crates/erly-genserver-blocking.md`).

## Scope

### Re-exports

```text
pub use erly_etf::Term;
pub use erly_node_substrate::GenCallEnvelope;
pub use erly_node_tokio::{Node, NodeError, NodeEvent};
pub use erly_symbols::{Atom, Pid};
```

`spawn_genserver` takes a `Node` and hands back a `Pid`,
`handle_node_event` a `NodeEvent`, the driver surfaces `NodeError`, and
`Term` / `GenCallEnvelope` are the `AsyncGenServer` callback
vocabulary. Alongside the `erly-genserver-core` group already
re-exported, that means an implementor needs no direct dependency on
the crates underneath.

### In scope

- `AsyncGenServer` trait with `fn init`, `fn handle_call`, `fn handle_cast`,
  `fn handle_info`, `fn handle_continue` (default: stop loud with
  `{bad_continue, Msg}`), `fn handle_sys` (default: ignore), `fn terminate`,
  all returning `impl Future + Send`; plus the pure (non-async) decision
  methods `fn init_timeout` (default `Infinity`), `fn init_continue`
  (default `None`), and `fn trap_exit` (default `false`). These mirror the
  sync `GenServer` trait method-for-method.
- **`trap_exit` wiring**: `spawn_genserver` reads `AsyncGenServer::trap_exit`
  at spawn time and sets the hosted mailbox's `trap_exit` flag via
  `SpawnOptions`. With `trap_exit() == true`, a linked-process EXIT is
  delivered as `{'EXIT', From, Reason}` to `handle_info` and the server
  survives; with the default `false`, an abnormal EXIT stops the server
  (the Killed-mailbox interception below). Mirrors the sync
  `spawn_genserver`, which reads `GenServer::trap_exit()`.
- **Init-continue chain**: before the first mailbox receive,
  `run_drive_loop` dispatches `AsyncGenServer::init_continue` (OTP's
  `{ok, State, {continue, Continue}}`) through `AsyncGenServer::handle_continue`
  via a crate-local async `dispatch_continue_async` that awaits the callback
  and reuses core's pure `continue_apply_from_reply` mapper, chaining on
  `ContinueApply::Chain` until the state settles (gen_server.erl:2290-2298
  runs the `{continue, _}` step ahead of the receive; `handle_action`
  decodes the continue action at gen_server.erl:2597). A continue leg
  returning a receive-timeout / hibernate owns the post-init disposition
  (so `init_timeout` is not additionally armed); a continue leg that stops
  runs `terminate` and returns. Callback-triggered continue (from
  `handle_call` / `handle_cast` / `handle_info`) remains unreachable pending
  the core "callback reply types cannot request a continue" gap; see
  `docs/crates/erly-genserver-core.md`.
- Reply types re-exported from core: `CallReply<S>` (`Reply`,
  `ReplyTimeout`, `ReplyHibernate`, `Defer`, `DeferTimeout`,
  `DeferHibernate`, `Stop`, `StopNoReply`), `CastReply<S>` (`Continue`,
  `ContinueTimeout`, `Hibernate`, `Stop`), `InfoReply<S>` (`Continue`,
  `ContinueTimeout`, `Hibernate`, `Stop`), `SysReply<S>` (`Reply`,
  `Ignore`).
- `spawn_genserver::<G>(node, name, init_args)`: async entry point.
  Returns `Pid` on success, `GenServerError<NodeError>` on failure.
- Drive loop event routing via core's `classify` over `SubstrateEvent`:
  - `SubstrateEvent::GenCall` routes to `handle_call`.
  - `{'$gen_cast', Msg}` decoded from `SubstrateEvent::Message` routes to
    `handle_cast`.
  - All other `Message` terms, synthesised `{'EXIT',_,_}`,
    `{'DOWN',_,_,_,_}`, `{nodeup,_}`, `{nodedown,_}` route to
    `handle_info`.
  - `SubstrateEvent::SysCall` routes to `handle_sys`.
  - `SubstrateEvent::SpawnRequest` is `Dispatch::Ignore` (a gen_server is
    not a spawn host).
- **Killed-mailbox interception**: `MailboxEvent::Killed` is intercepted
  before `SubstrateEvent::from` (which would map it to `Exit` and
  misroute it to `handle_info`). The real exit reason is forwarded verbatim
  to `terminate`, matching OTP's `gen_server.erl:2377-2379`. This is the
  one place the drive loop consumes `MailboxEvent` directly rather than
  through the `SubstrateEvent` bridge.
- **OTP-faithful init teardown**: on `G::init` failure,
  `substrate.terminate_local(&pid)` frees both the name registration and
  the mailbox slot (matching `gen_server:init_it/6`). A bare
  `unregister_name` would leak the mailbox slot under a supervisor restart
  loop.
- `GenServerError<NodeError>` re-exported from core: `Substrate(NodeError)`
  on pid allocation / name registration failure; `InitFailed { reason }`
  on init failure.
- `handle_node_event`: free-function peer-lifecycle driver; see "What
  this crate is" above.

### Out of scope

#### Out of domain

Inherits `erly-genserver-core`'s out-of-domain entries: concrete drive
loops over foreign runtimes, `AsyncGenServer` has no sync analogue here,
and `supervisor` behaviour belongs to `erly-supervisor-host-*`.

### Known gaps (in-domain, not yet implemented)

None. `trap_exit` is now wired from `AsyncGenServer::trap_exit` through
`spawn_genserver` (see the `trap_exit` wiring scope bullet), and the
continue surface is present on the async trait (`init_continue`,
`handle_continue`) and dispatched by `run_drive_loop` (see the
Init-continue chain scope bullet); `ContinueReply`, `ContinueApply`, and
`continue_apply_from_reply` are re-exported. The only continue path still
unreachable is callback-triggered continue (from `handle_call` /
`handle_cast` / `handle_info`), blocked on the core "callback reply types
cannot request a continue" gap and tracked there, not here.

### Deferred (with engineering reason)

- **Automatic name unregistration on stop.** Same trade-off as the
  blocking sibling: the drive loop does not call `unregister` when the
  server stops via a `Stop` reply. Callers that need auto-unregister
  can call `node.unregister_name(name)` from `terminate`. Threading the
  name into the drive loop is straightforward; the narrow open question
  is what to do when `terminate` itself panics before unregister runs.

## ADR-0008 oracle posture

**N/A** (citing ADR 0036, host-crate oracle carve-out).

As a thin async bridge over `erly-genserver-core`, this crate introduces
no new wire decoding and no independent decision rules beyond routing
callback futures. The N/A posture mirrors `erly-genserver-core`'s
reasoning: the callback-dispatch state machine has no remote OTP
`gen_server` component to differential against at this tier. Coverage is
the bridge integration tests (`tests/callback_dispatch.rs`,
`tests/handle_node_event.rs`, `tests/init_continue.rs`,
`tests/trap_exit.rs`) against a real `erly-node-tokio` node.

## Dependencies

- `erly-genserver-core` (layer 8, same-layer DAG per ADR 0009): reply
  enums (`CallReply`, `CastReply`, `InfoReply`, `SysReply`),
  `Dispatch` / `Outcome` / `ApplyResult`, `GenServerError<E>`, `classify`,
  the outcome mappers (`outcome_from_call_reply`,
  `outcome_from_cast_reply`, `outcome_from_info_reply`,
  `outcome_from_sys_reply`), and `apply_outcome`. The tokio drive loop
  composes these into its own async dispatch (`dispatch_async`) rather
  than reusing the sync `dispatch_event` from core, since the callbacks
  are `async fn`.
- `erly-node-substrate` (layer 6): `SubstrateEvent`, `SystemMessage`,
  `GenCallEnvelope` (used directly in the async trait).
- `erly-node-tokio` (layer 7): `Node`, `AsyncMailbox`, `MailboxEvent`,
  `NodeSubstrateGuard` (via `node.substrate().await`).
- `erly-symbols`: `Atom`, `Pid`.
- `erly-etf`: `Term`.
- `tokio` (features: `sync`, `rt`, `macros`): `tokio::spawn`.

## Runtime stance

Tokio-runtime bridge. Per-call `node.substrate().await` acquires the
substrate guard for `apply_outcome` dispatch. The drive loop runs as a
tokio task spawned by `spawn_genserver`.

## Performance budget

Inherits `erly-genserver-core`'s budget. Async call dispatch retains only
the caller PID and reply tag, then moves the request envelope into the
callback; it does not deep-clone the request payload. The drive loop is
I/O-bound (awaiting `AsyncMailbox::recv`). Deferred benchmarks per ADR
0015.

## Definition of done

- [x] `AsyncGenServer` trait with async `handle_sys` (default ignore) and
      all reply enums coming from core.
- [x] Drive loop consumes core's `classify` + mappers (routing logic not
      duplicated; async-vs-sync drift eliminated).
- [x] `apply_outcome` called via a transient substrate guard (never held
      across an `.await`).
- [x] Killed-mailbox interception: real reason forwarded to `terminate`
      (covered by `killed_mailbox_forwards_real_reason_to_terminate` in
      `tests/callback_dispatch.rs`, via `Node::exit` delivering
      `MailboxEvent::Killed` to a non-trapping process).
- [x] OTP-faithful `terminate_local` init teardown.
- [x] `GenServerError<E>` from core (typed source preserved, not
      stringified).
- [x] `handle_node_event` free-function helper, with 3 tests in
      `tests/handle_node_event.rs`.
- [x] `trap_exit` wired from `AsyncGenServer::trap_exit` through
      `spawn_genserver` (covered by `tests/trap_exit.rs`: a trapped EXIT
      reaches `handle_info` and the server survives; the default kills it).
- [x] Init-continue chain dispatched by `run_drive_loop` before the first
      mailbox receive (covered by `tests/init_continue.rs`: the chain runs
      in order, to completion, ahead of a mailbox message; the no-continue
      default dispatches no `handle_continue`).
- [x] `just gate` and `cargo test -p erly-genserver-tokio` green.
- [x] `cargo build --workspace` clean (no downstream breakage).

## Open questions

None.
