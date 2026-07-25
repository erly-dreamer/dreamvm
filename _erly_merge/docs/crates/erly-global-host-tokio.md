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
`erly-node-tokio`, `erly-symbols`, `erly-etf`. Test-only: `tokio`.

## Why a thin bridge

The tokio node exposes a synchronous `NodeSubstrate` surface via
`NodeSubstrateGuard`, obtained as
`Node::substrate().await -> NodeSubstrateGuard<'_>` (ADR 0034). This
bridge owns:

- The per-call shim: each operation that touches the substrate acquires the
  guard, dispatches to `erly_global_host_core::GlobalHost`, and drops the
  guard.
- The async surface that callers see (`async fn register_name`,
  `async fn whereis_name`, `async fn send`).
- The error type alias: `GlobalHostError = CoreError<NodeError>` so
  callers do not see the substrate-error type parameter.

`unregister_name`, `registered_names`, and `registered_count` are pure
registry operations -- no node lock is acquired.

## Surface

- `pub use erly_global_host_core::GlobalHostError as CoreError;` -- re-export of the substrate-generic error enum so callers can name variants without a direct `erly-global-host-core` dep.
- `pub type GlobalHostError = CoreError<NodeError>;` -- concrete error alias projecting `CoreError` over the tokio NodeError.
- `GlobalHost::new() -> Self` -- OTP-default duplicate-name behavior.
- `GlobalHost::new_allowing_multi_name() -> Self` -- opt into
  `global_multi_name_action = allow`.
- `GlobalHost::default()` -- same as `new`.
- `async fn register_name(&mut self, node: &Node, name: Term, pid: Pid) -> Result<(), GlobalHostError>`
- `fn unregister_name(&mut self, name: &Term)` -- synchronous; idempotent.
- `async fn whereis_name(&self, node: &Node, name: &Term) -> Option<Pid>`
- `async fn send(&self, node: &Node, name: &Term, message: Term) -> Result<Pid, GlobalHostError>`
  -- returns the recipient pid, delegated from the core.
- `fn registered_names(&self) -> Vec<Term>` -- synchronous.
- `fn registered_count(&self) -> usize` -- synchronous.

`GlobalHostError` is a type alias for
`erly_global_host_core::GlobalHostError<erly_node_tokio::NodeError>`.

See `docs/crates/erly-global-host-core.md` for full semantics (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, OTP references).

## Out of scope

All deferred and out-of-domain items live on `erly-global-host-core`:

### Out of domain

- `global:send/3` with resolver (function-dispatch indirection layer, not
  local-registry state).
- Thread ownership (async dispatch is the caller's responsibility via the
  tokio runtime; this bridge owns only the substrate-guard shim).

### Deferred (with engineering reason)

- Cluster-wide lock-set protocol (substantial engineering cost; four
  subsystems, none landed).
- `global:register_name/3` with resolve function (blocked on cluster-wide
  lock-set protocol).
- `global:trans/3,4` (requires lock-set protocol).
- Monitor-based departure detection (blocked on cluster-wide protocol,
  which brings the monitoring infrastructure).

This bridge declares no additional scope beyond the core.

---

## Test strategy

`tests/registry.rs` (17 tests) covers the core registry semantics over
a real `erly-node-tokio` `Node`: liveness gating, dead-pid overwrite,
remote-pid routing, multi-name opt-in, non-atom term names, `send`
semantics, `PidAlreadyRegistered`, idempotent unregister, and
`NotRegistered` on dead-pid send.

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
substrate guard; `unregister_name` / `registered_names` /
`registered_count` are pure registry ops with no node lock.

---

## Definition of done

- Async-shim bridge reaching blocking parity: `register_name`,
  `whereis_name`, `send` acquire `NodeSubstrateGuard` per call;
  `unregister_name`, `registered_names`, `registered_count` are pure
  registry ops (no guard).
- Core registry semantics tested in `tests/registry.rs` (17 tests):
  liveness gating, dead-pid overwrite, remote routing, multi-name
  opt-in, non-atom term names, `PidAlreadyRegistered`, idempotent
  unregister, `NotRegistered` on dead-pid send.
- Three blocking scenarios deferred (not yet in tokio suite): see
  Test strategy for the list.

---

## Open questions

None.
