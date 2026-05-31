# erly-genserver-tokio

**Status:** ready candidate -- parity reached; the `ready` flip rides the
host-fleet readiness pass (tracked in `backlog.md`), coherent across the
`-core` family, not piecemeal.

**Layer:** 8 (depends on `erly-genserver-core` at layer 8 same-layer DAG,
`erly-node-tokio` at layer 7; ADR 0009, ADR 0031)

**Purpose:** Thin async bridge over `erly-genserver-core`. Wires the
substrate-generic gen_server model onto `erly-node-tokio`'s async runtime.
The tokio sibling of `erly-genserver-blocking`, at full behavioural parity.

---

## What this crate adds

Everything shared with the blocking sibling lives in `erly-genserver-core`
(reply enums, `Outcome`, `ApplyResult`, `GenServerError<E>`, `classify`,
mappers, `apply_outcome`). This crate contributes only the async-specific
pieces:

- **`AsyncGenServer` trait** -- async methods (`init`, `handle_call`,
  `handle_cast`, `handle_info`, `handle_sys`, `terminate`) returning
  `impl Future + Send`. `handle_sys` has the same default-ignore
  implementation as `GenServer::handle_sys` in core. All reply enums
  come from core.
- **`spawn_genserver`** -- async entry point: acquires a substrate guard,
  allocates a local pid via `NodeSubstrate::spawn_local_named`, calls
  `G::init`, and spawns the drive loop as a tokio task.
- **Internal async `dispatch_async`** -- mirrors core's sync
  `dispatch_event` exactly, with `.await` on each callback. Consumes
  core's `classify` + mappers; routing logic is not duplicated.
- **`run_drive_loop`** (private) -- the async convenience driver, owned
  internally by `spawn_genserver`.

All other public items are re-exported from `erly-genserver-core`.

---

## Scope

### In scope

- `AsyncGenServer` trait with `fn init`, `fn handle_call`, `fn handle_cast`,
  `fn handle_info`, `fn handle_sys` (default: ignore), `fn terminate` --
  all returning `impl Future + Send`.
- Reply types re-exported from core: `CallReply<S>` (`Reply`, `Defer`,
  `Stop`), `CastReply<S>` (`Continue`, `Stop`), `InfoReply<S>`
  (`Continue`, `Stop`), `SysReply<S>` (`Reply`, `Ignore`).
- `spawn_genserver::<G>(node, name, init_args)` -- async entry point.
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

### Out of scope

- **No automatic name unregistration on stop** (deferred, same trade-off as
  the blocking sibling): the drive loop does not call `unregister` when the
  server stops via a `Stop` reply. Consumers that need auto-unregister
  should call it from `terminate`.
- **No `trap_exit` opt-in from `spawn_genserver`** (deferred; low consumer
  demand): the default mailbox uses `trap_exit = false`. Consumers that want
  to trap exits must subscribe a custom mailbox and wire the drive loop
  manually.
- **NodeUp / NodeDown delivery from the convenience driver** (deferred,
  engineering-bounded): the shipped `run_drive_loop` waits on the mailbox
  only and does not pump node events. `SubstrateEvent::NodeUp` /
  `NodeDown` arms are handled correctly by `classify` (so a BYO loop
  feeding node events works), but the convenience driver does not deliver
  them. A proper fix requires the tokio awaitable node-event primitive (a
  node-tier change). Tracked in `backlog.md` (latent bugs #1/#2).

---

## Dependencies

- `erly-genserver-core` (layer 8, same-layer DAG per ADR 0009) -- reply
  enums, `Outcome`, `ApplyResult`, `GenServerError<E>`, `classify`, mappers,
  `apply_outcome`, `dispatch_event`.
- `erly-node-substrate` (layer 6) -- `SubstrateEvent`, `SystemMessage`,
  `GenCallEnvelope` (used directly in the async trait).
- `erly-node-tokio` (layer 7) -- `Node`, `AsyncMailbox`, `MailboxEvent`,
  `NodeSubstrateGuard` (via `node.substrate().await`).
- `erly-symbols` -- `Atom`, `Pid`.
- `erly-etf` -- `Term`.
- `tokio` (features: `sync`, `rt`, `macros`) -- `tokio::spawn`.

---

## Performance budget

Cold path: no measurements required; the drive loop is I/O-bound (awaiting
`AsyncMailbox::recv`); callback dispatch overhead is negligible. Deferred
benchmarks per ADR 0015.

---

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
- [x] `just gate` and `cargo test -p erly-genserver-tokio` green (14 tests).
- [x] `cargo build --workspace` clean (no downstream breakage).
