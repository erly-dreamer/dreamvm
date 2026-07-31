# erly-global-host-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin blocking-runtime bridge for `erly-global-host-core`: pins the host's
mailbox type parameter to `erly_node_blocking::Mailbox`, specialises
`GlobalHostError` to the blocking node's substrate error, and supplies the
one drive-loop helper the host needs.

**Layer:** 8 (depends on `erly-global-host-core` at layer 8, same-layer DAG
per ADR 0009; pairs with `erly-node-blocking` at layer 7, and on
`erly-node-substrate` at layer 6 for the `SubstrateEvent` lift).

**Dependencies:** `erly-global-host-core` (the substrate-generic host),
`erly-node-blocking` (the concrete substrate and its `MailboxEvent`),
`erly-node-substrate` (`SubstrateEvent`). Test-only: `erly-epmd-blocking`,
`erly-etf`, `erly-symbols`.

## Why a thin bridge

The blocking node implements `NodeSubstrate` directly (ADR 0034), so every
registry method on `erly_global_host_core::GlobalHost` -- which already
accepts `&S: NodeSubstrate` or `&mut S` -- composes against an
`erly_node_blocking::Node` with no wrapping. Two things do belong at the
bridge tier: pinning the host's mailbox type parameter so callers write
`GlobalHost` rather than `GlobalHost<erly_node_blocking::Mailbox>`, and
lifting the node's concrete `MailboxEvent` to the substrate-neutral
`SubstrateEvent` the core consumes. There is no per-call shim on the
registry methods.

## Surface

- `pub type GlobalHost =
  erly_global_host_core::GlobalHost<erly_node_blocking::Mailbox>;` -- the
  full substrate-generic surface (`with_substrate`,
  `with_substrate_allowing_multi_name`, `with_pid`,
  `with_pid_allowing_multi_name`, `self_pid`, `mailbox`,
  `register_name`, `unregister_name`, `whereis_name`, `send`,
  `handle_event`, `registered_names`, `registered_count`) with the mailbox
  type parameter hidden. For callers, `S = erly_node_blocking::Node`.
  `with_substrate` is the default here -- the blocking `Node` really spawns
  a process, so it produces a pid and a mailbox that are consistent by
  construction. `with_pid(pid, mailbox)` binds the host to a pid the caller
  already owns (`Node::local_pid` + `Node::subscribe`), for a caller that
  wants the registry's monitor downs to land in a mailbox its poll loop
  already drains rather than in a second one; see the core scope doc for
  what goes silently wrong if `self_pid` is not the pid whose mailbox the
  caller drives.
- `pub fn handle_mailbox_event(host: &mut GlobalHost, event: MailboxEvent)`
  -- feeds one drained mailbox event into the host, lifting it to a
  `SubstrateEvent` via the `From<MailboxEvent>` impl in
  `erly-node-blocking`. This is what turns a registered process's exit into
  a deleted registration. Takes no `Node` and returns nothing: deleting a
  registration in response to a fired monitor touches no substrate
  operation and cannot fail.
- `pub type GlobalHostError = CoreError<erly_node_blocking::NodeError>;` --
  the core's generic error specialised to the blocking node's substrate
  (`CoreError` is the re-exported
  `erly_global_host_core::GlobalHostError`).

### Drive loop

A `global` host reads from one channel: its own mailbox, carrying the
monitor downs for the local pids it registered. Drain it from the poll loop
alongside whatever else the application drives:

```rust,ignore
let mut global = GlobalHost::with_substrate(&mut node)?;
loop {
    node.poll(Duration::from_millis(100));
    while let Ok(Some(ev)) = global.mailbox().try_recv() {
        handle_mailbox_event(&mut global, ev);
    }
}
```

There is no `handle_node_event` sibling: unlike the `pg` host, whose overlay
tracks peers, this local-node registry holds no cross-node state, so peer
connect/disconnect changes nothing about it.

See `docs/crates/erly-global-host-core.md` for full scope (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, the monitor-cleanup design, OTP references).

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `NodeError` (from `erly-node-blocking`) -- the node, mailbox and event
  types this bridge's public functions take and return.

## Out of scope

All deferred and out-of-domain items live on `erly-global-host-core`:

### Out of domain

- `global:send/3` with resolver (function-dispatch indirection layer, not
  local-registry state).
- Thread ownership (this bridge owns no thread; the drive loop is the
  caller's).

### Deferred (with engineering reason)

- Cluster-wide lock-set protocol (substantial engineering cost; four
  subsystems, none landed).
- `global:register_name/3` with resolve function (blocked on cluster-wide
  lock-set protocol).
- `global:trans/3,4` (requires lock-set protocol).
- Immediate `noproc` `DOWN` when registering an already-dead local pid (an
  `erly-node-blocking` `monitor` gap, not a host one).
- Monitoring remote pids (distribution-layer concern; the read path makes no
  liveness claim about remote pids either).

This bridge declares no additional scope beyond the core.

---

## Concrete-Node configuration

The blocking node should be configured with
`GlobalStrategy::HonestStub` (the default) so peer `global:sync` requests
are replied to with "no names", which is truthful for a local-only
registry. `GlobalStrategy::Refuse` is also valid if the caller wants to
decline cluster participation entirely.

---

## Test strategy

`tests/registry.rs` exercises the full registry surface over a real
`erly-node-blocking` `Node` (subscribed mailboxes for liveness, dead-pid
overwrite, remote-pid routing, multi-name opt-in, non-atom term names) plus
the monitor lifecycle the stub substrate cannot model: a holder's `exit`
delivers a real monitor down to the host's mailbox and
`handle_mailbox_event` deletes the registration; only local registrations
take a monitor; `unregister_name` and the overwrite path release it, read
through `Node::_test_monitor_registry_len`. The cross-substrate behavioural
proof lives in `erly-global-host-core/tests/cross_substrate.rs`.

Differential oracle (ADR 0008): N/A at v0.1 -- local registry is in-memory
state with no wire format to differential against. The wire-format surface
-- `global` peer messages for cluster-wide synchronisation -- is
out-of-domain for this crate per the out-of-scope cluster-protocol entry;
if a future `erly-global-distributed` crate adds them, the oracle ships
there.

---

## Performance budget

Inherits from `erly-global-host-core`: cold-path HashMap ops; no
bridge-introduced overhead. Benchmarks deferred per ADR 0015; trigger: a
caller with a measured name-resolution latency concern.

---

## Runtime stance

Blocking bridge over `erly-global-host-core`: a mailbox-pinned type alias
plus one event-lift helper. Pairs with `erly-node-blocking` (which
implements `NodeSubstrate` directly per ADR 0034). The bridge owns no
thread and never waits: draining the host's mailbox is the caller's poll
loop's job.

---

## Definition of done

- Mailbox-pinned `GlobalHost` alias exposing the full substrate-generic
  surface, plus the `GlobalHostError` specialisation.
- `handle_mailbox_event` drive-loop helper lifting `MailboxEvent` to
  `SubstrateEvent`.
- Real-Node tests covering liveness gating, dead-pid overwrite, remote
  routing, multi-name opt-in, non-atom term names, and the monitor
  lifecycle (`tests/registry.rs`).

---

## Open questions

None.
