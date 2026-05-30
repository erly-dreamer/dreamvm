# erly-supervisor-host-tokio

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

**Purpose:** Local supervisor tree hosted by `erly-node-tokio`. The tokio
sibling of `erly-supervisor-host-blocking`.

---

## Scope

> **Provisional pre-ADR-0034 sketch.** The current concrete
> implementation predates both the maturity of
> `erly-supervisor-host-blocking` (the canonical OTP-faithful host) and
> the `NodeSubstrate` seam (ADR 0034). It binds to a concrete
> `erly-node-tokio` `Node` and mirrors an early cut of the blocking
> host; it does **not** carry the blocking sibling's full OTP-fidelity
> surface (see "Deferred to the ADR-0034 generic rebuild" below). Per
> the substrate-seam note at the top of this doc, this host is rebuilt
> generic over `NodeSubstrate`, at which point the OTP-service logic is
> written **once** and the tokio host inherits the blocking sibling's
> behaviour rather than maintaining a divergent concrete port. The
> behaviours listed as deferred below are therefore not built into this
> concrete crate: doing so would duplicate logic the generic rebuild
> discards. The blocking sibling
> (`docs/crates/erly-supervisor-host-blocking.md`) is the reference for
> the target behaviour.

### In scope

- `SupervisorHost::with_node(&Node, RestartStrategy, max_restarts, max_seconds)` --
  async constructor; allocates a local pid and subscribes a `trap_exit = true`
  mailbox via `Node::spawn_local`.
- `RestartStrategy`: `OneForOne`, `OneForAll`, `RestForOne`, `SimpleOneForOne`.
- `ChildSpec` -- `id: Atom`, `start_fn: StartFn` (Arc'd async closure returning
  `Pid`), `restart_type: RestartType`, `shutdown_timeout_ms: u64`,
  `child_type: ChildType`.
- `RestartType`: `Permanent`, `Transient`, `Temporary`.
- `ChildType`: `Worker`, `Supervisor`.
- `start_child` -- named child start (async); rejected for `SimpleOneForOne`.
- `start_dynamic_child` -- dynamic child start for `SimpleOneForOne` (async).
- `terminate_child` -- send exit + demonitor + remove entry (async).
- `which_children` -- snapshot of `(id, pid, child_type, restart_type)`.
- `count_children` -- `specs / workers / supervisors / active` counts.
- Restart intensity: `IntensityTracker` sliding-window tracker over
  `(max_restarts, max_seconds)`; returns
  `Err(SupervisorHostError::MaxRestartIntensityExceeded)` when exceeded.
- `handle_mailbox_event(MailboxEvent, &Node)` -- consumer drives the host from
  their async event loop; handles `MonitorDown` (primary child-down signal) and
  `Exit` variants.
- `SupervisorHostError`: `Node`, `ChildAlreadyRegistered`, `ChildNotFound`,
  `ChildStartFailed`, `MaxRestartIntensityExceeded`,
  `SimpleOneForOneRequiresDynamic`.
- `StartFn` type alias: `Arc<dyn for<'a> Fn(&'a Node) -> BoxFuture<'a,
  Result<Pid, SupervisorHostError>> + Send + Sync + 'static>`.

### Out of scope

- **No task ownership**: the supervisor does not spawn a tokio task; consumers
  drive it from their own async loop (out-of-domain; same discipline as the
  blocking sibling).
- **No `sys:` message handling** at the supervisor level (deferred; no consumer
  need yet; `erly-node-tokio` would need a dedicated sys-message path).
- **No distributed supervisor** (out-of-domain; `SupervisorHost` is local-node
  only).
- **No `which_children` pid liveness verification** (deferred; same trade-off
  as the blocking sibling: pid is last-known until a `MonitorDown` fires).
- **Local children only**: `Node::monitor` fires `MonitorDown` for local-pid
  targets when `Node::exit` is called. Remote-pid monitor wire sends remain
  deferred, so the supervisor works correctly for local-pid children only.

#### Deferred to the ADR-0034 generic rebuild

These are in-domain OTP supervisor behaviours that the canonical
blocking sibling (`erly-supervisor-host-blocking`) already implements
and that a tool builder hosting a supervisor tree expects. They are
**not** built into this concrete crate, and the reason is an engineering
one, not "no consumer yet": the supervisor host logic is lifted to
generic-over-`NodeSubstrate` per ADR 0034, written once with the
blocking host as the reference. Implementing them in the concrete tokio
port now produces a divergent second copy the generic rebuild discards.
The gate to building them here is the ADR-0034 seam landing and the
supervisor host being rebuilt generic; until then the concrete crate is
not hardened toward `ready`.

- **Structured shutdown enforcement (`do_terminate_one`).** OTP
  `shutdown/1` (`supervisor.erl:1609-1657`) sets a monitor, sends the
  configured exit reason, and blocks until the child's `DOWN` arrives,
  escalating `shutdown -> kill` on timeout. This crate's
  `do_terminate_one` sends `exit(pid, shutdown)` and clears `pid`
  immediately -- fire-and-forget, no wait, no escalation, so a child
  that ignores `shutdown` is leaked (its `pid` is cleared and monitor
  dropped before it is confirmed dead). The blocking sibling's landed
  synchronous shutdown (monitor-and-wait + `brutal_kill` / `Timeout` /
  `Infinity` escalation, pid cleared only after the `DOWN` is consumed)
  is the target shape.
- **The `Shutdown` shape (`brutal_kill | timeout() | infinity`).** OTP's
  per-child `shutdown` is `brutal_kill | non_neg_integer() | infinity`
  with `worker => 5000` and `supervisor => infinity` defaults
  (`supervisor.erl:2177-2180`). This crate carries a bare
  `shutdown_timeout_ms: u64` field that no method reads and a
  `ChildType` that termination ignores; the blocking sibling models the
  full `Shutdown` enum and honours it. The dead `shutdown_timeout_ms`
  field and decorative `ChildType` are replaced by that enum in the
  rebuild, not patched in place here.
- **`simple_one_for_one` shared-spec semantics.** OTP keys dynamic
  children by pid against one shared `#child{}` record:
  `which_children` reports `undefined` as the id
  (`supervisor.erl:1162-1167`) and `terminate_child` requires a pid,
  rejecting an atom id with `{error, simple_one_for_one}`
  (`supervisor.erl:1099-1101`). This crate stores a per-child
  `ChildEntry` and terminates / lists by `id`. The blocking sibling's
  `undefined`-id reporting and `SimpleOneForOneTerminateByPid` are the
  target shape.
- **`try_again_restart` deferred retry.** On a (re-)start failure during
  a group restart, OTP marks the child `{restarting, _}`, reports the
  error, and casts `try_again_restart` to self
  (`supervisor.erl:1550-1569`) rather than tearing the supervisor down.
  This crate returns `Err(ChildStartFailed)` immediately. The blocking
  sibling's consumer-driven `has_pending_retries()` / `drive_retries`
  and `ChildStatus::Restarting` are the target shape.
- **`auto_shutdown` / `significant` (OTP 24+).** OTP's
  `do_auto_shutdown/2` (`supervisor.erl:1446-1470`) terminates the
  supervisor when significant children exit under
  `any_significant` / `all_significant`. This crate has neither the
  `significant` child flag nor the `auto_shutdown` policy. The blocking
  sibling's `AutoShutdown` + `ChildSpec::significant` +
  `validSignificant` / `validAutoShutdownForStrategy` validation is the
  target shape.
- **Intensity off-by-one.** `IntensityTracker::record_restart` pushes
  the new restart before checking the limit, so the exceeding restart is
  recorded; OTP's `add_restart/1` (`supervisor.erl:2273-2281`) does not
  prepend on the `{terminate, State}` branch. Zero observable impact
  (the supervisor stops on exceed either way), but the blocking
  sibling's check-then-push (`len() >= max_restarts` before `push_back`)
  is the faithful form the rebuild adopts.

---

## Dependencies

- `erly-node-tokio` (layer 7) -- `Node`, `AsyncMailbox`, `MailboxEvent`,
  `MonitorTarget`.
- `erly-symbols` -- `Atom`, `Pid`, `Ref`.
- `erly-etf` -- `Term`.
- `thiserror` -- error derive.
- `tokio` (features: `sync`, `rt`, `macros`).

---

## Performance budget

- Cold path: no measurements required; the drive loop is I/O-bound (awaiting
  mailbox events); restart dispatch overhead is negligible.
- Deferred benchmarks per ADR 0015.

## Known coupling (latent node bug)

The normal-exit tests drive a child's *normal completion* via
`node.exit(pid, normal)`. That is an OTP-incorrect stand-in -- a process exits
`normal` by RETURNING (firing `DOWN(normal)` to monitors), not by an external
`exit/2` -- and it only works because `erly-node-tokio`'s `Node::exit`
currently (buggily) kills on `exit(pid, normal)`. erly-node has no real "local
process completed with reason R -> `DOWN(R)`" primitive yet (`terminate_local`
only unregisters names). When the `Node::exit` signal-rule bug is fixed (which
makes `exit(pid, normal)` a no-op per OTP), these tests AND this host's whole
normal-exit path must move onto a new process-normal-completion primitive.
Tracked together in `docs/process/backlog.md` (Known bugs -- "`Node::exit`
exit-signal kill/normal rules + the missing normal-completion primitive").
Note this also gates the host-fleet retrofit of `erly-supervisor-host-tokio`
onto `NodeSubstrate` (it is still concrete `with_node(&Node)`).
