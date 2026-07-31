# erly-global-host-tokio

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin tokio-runtime bridge for `erly-global-host-core`: async wrappers
around the substrate-generic local global registry, dispatched via
`Node::substrate().await` on `erly-node-tokio`.

**Layer:** 8 (depends on `erly-global-host-core` at layer 8, same-layer DAG
per ADR 0009; pairs with `erly-node-tokio` at layer 7).

**Dependencies:** `erly-global-host-core` (the substrate-generic host),
`erly-node-tokio`, `erly-node-substrate` (`SubstrateEvent`, for the
drive-loop event lift), `erly-symbols`, `erly-etf`. Test-only: `tokio`.

## Why a thin bridge

The tokio node exposes a synchronous `NodeSubstrate` surface via
`NodeSubstrateGuard`, obtained as
`Node::substrate().await -> NodeSubstrateGuard<'_>` (ADR 0034). This
bridge owns:

- The per-call shim: each operation that touches the substrate acquires the
  guard, dispatches to `erly_global_host_core::GlobalHost`, and drops the
  guard.
- The async surface that callers see (`async fn with_node`,
  `async fn register_name`, `async fn unregister_name`,
  `async fn whereis_name`, `async fn send`), and the mailbox type parameter
  pinned to `erly_node_tokio::AsyncMailbox`.
- The drive-loop event lift: `handle_mailbox_event` maps the node's concrete
  `MailboxEvent` to the substrate-neutral `SubstrateEvent` the core consumes.
- The error type alias: `GlobalHostError = CoreError<NodeError>` so
  callers do not see the substrate-error type parameter.

`handle_mailbox_event`, `registered_names`, and `registered_count` are pure
registry operations -- no node lock is acquired.

## Surface

- `pub use erly_global_host_core::GlobalHostError as CoreError;` -- re-export of the substrate-generic error enum so callers can name variants without a direct `erly-global-host-core` dep.
- `pub type GlobalHostError = CoreError<NodeError>;` -- concrete error alias projecting `CoreError` over the tokio NodeError.
- `async fn GlobalHost::with_node(node: &Node) -> Result<Self, GlobalHostError>`
  -- OTP-default duplicate-name behavior; spawns the host's own local pid
  and mailbox on `node`.
- `async fn GlobalHost::with_node_allowing_multi_name(node: &Node) -> Result<Self, GlobalHostError>`
  -- same, opting into `global_multi_name_action = allow`.
- `fn GlobalHost::with_pid(self_pid: Pid, mailbox: AsyncMailbox) -> Self`
  -- binds the host to a pid and mailbox the caller already owns, delegating
  to `erly_global_host_core::GlobalHost::with_pid`. Not `async` and takes no
  `Node`: nothing is allocated from the substrate, so there is no guard to
  acquire and no error to surface.
- `fn GlobalHost::with_pid_allowing_multi_name(self_pid: Pid, mailbox: AsyncMailbox) -> Self`
  -- the `global_multi_name_action = allow` counterpart.

**Which constructor.** `with_node` is the default: the tokio `Node` really
spawns a process, so the pid and the mailbox are consistent by construction.
`with_pid` is for a caller that already owns the process the registry should
run as -- typically a pid from an earlier `Node::spawn_local` whose mailbox
the drive loop already selects on, so the registry's monitor downs arrive in
that one mailbox instead of a second one. The pair exists here so the tokio
bridge matches the blocking one, which exposes the core's constructors
directly through its type alias. See the core scope doc for what goes
silently wrong if `self_pid` is not the pid whose mailbox the caller drives.
- `fn self_pid(&self) -> &Pid` -- the host's own pid, the `from` of every
  monitor it takes.
- `fn mailbox(&mut self) -> &mut AsyncMailbox` -- the host's mailbox, where
  its monitor downs land.
- `fn handle_mailbox_event(&mut self, event: MailboxEvent)` -- feeds one
  drained mailbox event into the core, deleting the registration a fired
  monitor guarded. Not `async` and takes no `Node`: it touches no substrate
  operation and cannot fail.
- `async fn register_name(&mut self, node: &Node, name: Term, pid: Pid) -> Result<(), GlobalHostError>`
  -- monitors a local pid; a remote pid is left unmonitored.
- `async fn unregister_name(&mut self, node: &Node, name: &Term)` --
  idempotent; takes the guard only to release the monitor.
- `async fn whereis_name(&self, node: &Node, name: &Term) -> Option<Pid>`
- `async fn send(&self, node: &Node, name: &Term, message: Term) -> Result<Pid, GlobalHostError>`
  -- returns the recipient pid, delegated from the core.
- `fn registered_names(&self) -> Vec<Term>` -- synchronous.
- `fn registered_count(&self) -> usize` -- synchronous.

### Drive loop

A `global` host reads from one channel: its own mailbox, carrying the
monitor downs for the local pids it registered. Drain it from the drive
loop, alongside whatever else the application awaits:

```rust,ignore
let mut global = GlobalHost::with_node(&node).await?;
loop {
    match global.mailbox().recv().await {
        Ok(event) => global.handle_mailbox_event(event),
        Err(_closed) => break,
    }
}
```

There is no `handle_node_event` sibling: unlike the `pg` host, whose overlay
tracks peers, this local-node registry holds no cross-node state, so peer
connect/disconnect changes nothing about it.

`GlobalHostError` is a type alias for
`erly_global_host_core::GlobalHostError<erly_node_tokio::NodeError>`.

See `docs/crates/erly-global-host-core.md` for full semantics (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, the monitor-cleanup design, OTP references).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `AsyncMailbox`, `MailboxEvent`, `Node`, `NodeError` (from
  `erly-node-tokio`) -- the node, mailbox and event types this bridge's
  public functions take and return.
- `Pid` (from `erly-symbols`) -- the identity type this crate's public
  signatures take and return.

## Out of scope

All deferred and out-of-domain items live on `erly-global-host-core`:

### Out of domain

- `global:send/3` with resolver (function-dispatch indirection layer, not
  local-registry state).
- Thread ownership (async dispatch is the caller's responsibility via the
  tokio runtime; this bridge owns only the substrate-guard shim and the
  event lift, and never waits on the host's mailbox itself).

### Deferred (with engineering reason)

- Cluster-wide lock-set protocol (substantial engineering cost; four
  subsystems, none landed).
- `global:register_name/3` with resolve function (blocked on cluster-wide
  lock-set protocol).
- `global:trans/3,4` (requires lock-set protocol).
- Immediate `noproc` `DOWN` when registering an already-dead local pid (an
  `erly-node-tokio` `monitor` gap, not a host one).
- Monitoring remote pids (distribution-layer concern; the read path makes no
  liveness claim about remote pids either).

This bridge declares no additional scope beyond the core.

---

## Test strategy

`tests/registry.rs` covers the core registry semantics over a real
`erly-node-tokio` `Node`: liveness gating, dead-pid overwrite, remote-pid
routing, multi-name opt-in, non-atom term names, `send` semantics,
`PidAlreadyRegistered`, idempotent unregister, and `NotRegistered` on
dead-pid send. It also covers the monitor lifecycle the stub substrate
cannot model: a holder's `exit` delivers a real monitor down to the host's
mailbox and `handle_mailbox_event` deletes the registration; only local
registrations take a monitor, and `unregister_name` releases it, read
through `Node::_test_monitor_registry_len`.

Three blocking scenarios are not yet present in the tokio suite:
`whereis_name_returns_pid_after_subscribe`,
`send_distinguishes_same_name_different_creation_as_remote`, and
`distinct_term_names_do_not_collide`. These are deferred; the core
semantics they exercise are covered by the blocking sibling and the
cross-substrate battery. The blocking sibling's different-pids /
different-names and default multi-name rejection scenarios are covered
here by `registered_names_and_count` / `multi_name_allowed_with_opt_in`
and `pid_already_registered_default`.

The cross-substrate behavioural proof lives in
`erly-global-host-core/tests/cross_substrate.rs`.

Differential oracle (ADR 0008): N/A at v0.1 -- local registry is in-memory
state with no wire format to differential against. The wire-format surface
-- `global` peer messages for cluster-wide synchronisation -- is
out-of-domain for this crate per the out-of-scope cluster-protocol entry;
if a future `erly-global-distributed` crate adds them, the oracle ships
there.

---

## Performance budget

Inherits from `erly-global-host-core`: cold-path HashMap ops; per-call
guard acquisition adds one tokio mutex acquire/release. Benchmarks deferred
per ADR 0015; trigger: a caller with a measured name-resolution latency
concern.

---

## Runtime stance

Tokio-runtime bridge. Per-call `Node::substrate().await` acquires the
substrate guard; `handle_mailbox_event` / `registered_names` /
`registered_count` are pure registry ops with no node lock. The bridge owns
no task and never waits on the host's mailbox: draining it is the caller's
drive loop's job.

---

## Definition of done

- Async-shim bridge reaching blocking parity: `with_node`,
  `register_name`, `unregister_name`, `whereis_name`, `send` acquire
  `NodeSubstrateGuard` per call; `with_pid`, `handle_mailbox_event`,
  `registered_names`, `registered_count` are pure registry ops (no guard).
- Both construction paths, matching the blocking sibling: `with_node` /
  `with_node_allowing_multi_name` (the node spawns the host's pid and
  mailbox) and `with_pid` / `with_pid_allowing_multi_name` (the caller
  supplies them).
- `handle_mailbox_event` drive-loop helper plus the `self_pid` / `mailbox`
  accessors it needs.
- Core registry semantics tested in `tests/registry.rs`: liveness gating,
  dead-pid overwrite, remote routing, multi-name opt-in, non-atom term
  names, `PidAlreadyRegistered`, idempotent unregister, `NotRegistered` on
  dead-pid send, and the monitor lifecycle.
- Three blocking scenarios deferred (not yet in tokio suite): see
  Test strategy for the list.

---

## Open questions

None.
