# rizer-supervisor-host-tokio

**Status:** anticipated (Wave 7 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Local supervisor tree hosted by `rizer-node-tokio`. The tokio
sibling of `rizer-supervisor-host-blocking`.

---

## Scope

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
  need yet; `rizer-node-tokio` would need a dedicated sys-message path).
- **No distributed supervisor** (out-of-domain; `SupervisorHost` is local-node
  only).
- **No structured shutdown timeout enforcement**: `terminate_child` sends an
  exit and removes the entry; it does not await child acknowledgement within
  `shutdown_timeout_ms` (deferred; requires a second monitor or a task+timer,
  complicates the drive loop; OTP enforces timeouts in the supervisor process
  itself, not at the data-structure level).
- **No `which_children` pid liveness verification** (deferred; same trade-off
  as the blocking sibling: pid is last-known until a `MonitorDown` fires).
- **Mode A only at v0.1**: `Node::monitor` fires `MonitorDown` for local-pid
  targets when `Node::exit` is called; remote-pid monitor wire sends are
  deferred until Mode B/C lands. The supervisor works correctly for local-pid
  children in the current Mode-A node.

---

## Dependencies

- `rizer-node-tokio` (layer 7) -- `Node`, `AsyncMailbox`, `MailboxEvent`,
  `MonitorTarget`.
- `rizer-symbols` -- `Atom`, `Pid`, `Ref`.
- `rizer-etf` -- `Term`.
- `thiserror` -- error derive.
- `tokio` (features: `sync`, `rt`, `macros`).

---

## Performance budget

- Cold path: no measurements required; the drive loop is I/O-bound (awaiting
  mailbox events); restart dispatch overhead is negligible.
- Deferred benchmarks per ADR 0015.
