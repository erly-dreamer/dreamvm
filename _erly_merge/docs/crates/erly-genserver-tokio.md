# erly-genserver-tokio

**Status:** anticipated (Wave 7 of the concurrency buildout)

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

**Purpose:** Async gen_server callback model for tokio Rust-side BEAM
processes hosted by `erly-node-tokio`. The tokio sibling of
`erly-genserver-blocking`.

---

## Scope

### In scope

- `AsyncGenServer` trait with `fn init`, `fn handle_call`, `fn handle_cast`,
  `fn handle_info`, `fn terminate` -- all returning `impl Future + Send`.
- Reply types: `CallReply<S>` (`Reply`, `Defer`, `Stop`),
  `CastReply<S>` (`Continue`, `Stop`), `InfoReply<S>` (`Continue`, `Stop`).
- `spawn_genserver::<G>(node, name, init_args)` -- async entry point that
  allocates a local pid, registers it under `name` atomically via
  `Node::spawn_local_named`, calls `G::init`, and spawns the drive loop as a
  tokio task. Returns `Pid` on success, `GenServerError` on failure.
- Drive loop event routing:
  - Inbound dist `'$gen_call'` messages arrive pre-decoded as
    `MailboxEvent::GenCall { envelope }` (the node decodes them at the dist
    boundary) and route directly to `handle_call`. For local-delivery paths
    that arrive as a raw `MailboxEvent::Message`, the drive loop also applies
    `decode_gen_call` to detect a `'$gen_call'` envelope and falls through on
    non-match.
  - `{'$gen_cast', Msg}` envelope stripping routes to `handle_cast`.
  - All other `Message` terms route to `handle_info`.
  - `MailboxEvent::Exit { from, reason }` surfaces as
    `{'EXIT', From, Reason}` to `handle_info` (matching the blocking sibling).
  - `MailboxEvent::MonitorDown { ref_, target, reason }` surfaces as
    `{'DOWN', Ref, 'process', Target, Reason}` to `handle_info` (OTP
    gen_server convention).
  - `MailboxEvent::Killed { from, reason }` calls `terminate` and exits the task.
- `GenServerError`: `Node(NodeError)` and `InitFailed { reason: Term }`.

### Out of scope

- **No `sys:` message handling**: `erly-node-tokio` now delivers inbound sys
  messages as `MailboxEvent::SysCall`, but `AsyncGenServer` has no `handle_sys`
  callback yet, so the drive loop drops `SysCall` events. sys support is
  deferred until `handle_sys` lands on the async trait (out-of-scope deferred;
  the blocking sibling routes `SysCall` to its `handle_sys`).
- **No automatic name unregistration on stop**: the drive loop does not call
  `node.unregister_name` when the server stops via a `Stop` reply. The pid's
  mailbox closes but the name stays registered; consumers that need auto-
  unregister should call `node.unregister_name` from `terminate`.
  (Deferred; the blocking sibling has the same trade-off; a future cleanup
  could thread the name into the drive loop.)
- **No `trap_exit` opt-in from `spawn_genserver`**: the default mailbox uses
  `trap_exit = false`. Consumers that want to trap exits must subscribe a
  custom mailbox and wire the drive loop manually. (Deferred; low consumer
  demand so far.)

---

## Dependencies

- `erly-node-tokio` (layer 7) -- `Node`, `AsyncMailbox`, `MailboxEvent`,
  `GenCallEnvelope`, `decode_gen_call`.
- `erly-symbols` -- `Atom`, `Pid`, `MonitorTarget`.
- `erly-etf` -- `Term`.
- `thiserror` -- error derive.
- `tokio` (features: `sync`, `rt`, `macros`) -- `tokio::spawn`.

---

## Performance budget

- Cold path: no measurements required; the drive loop is I/O-bound (awaiting
  `AsyncMailbox::recv`); callback dispatch overhead is negligible.
- Deferred benchmarks per ADR 0015.
