# erly-global-host-tokio

**Status:** ready candidate. Thin tokio-runtime bridge for
`erly-global-host-core`: async wrappers around the substrate-generic local
global registry, dispatched via `Node::substrate().await` on
`erly-node-tokio`.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here. Status stays `ready candidate` until
that walk lands.

**Layer:** 8 (depends on `erly-global-host-core` at layer 8, same-layer DAG
per ADR 0009; pairs with `erly-node-tokio` at layer 7).

**Dependencies:** `erly-global-host-core` (the substrate-generic host),
`erly-node-tokio`, `erly-symbols`, `erly-etf`. Test-only: `tokio`.

## Why a thin bridge

The tokio node exposes a synchronous `NodeSubstrate` surface via
`NodeSubstrateGuard`, obtained as
`Node::substrate().await -> NodeSubstrateGuard<'_>` (ADR 0034/0035). This
bridge owns:

- The per-call shim: each operation that touches the substrate acquires the
  guard, dispatches to `erly_global_host_core::GlobalHost`, and drops the
  guard.
- The async surface that consumers see (`async fn register_name`,
  `async fn whereis_name`, `async fn send`).
- The error type alias: `GlobalHostError = CoreError<NodeError>` so
  consumers do not see the substrate-error type parameter.

`unregister_name`, `registered_names`, and `registered_count` are pure
registry operations -- no node lock is acquired.

## Surface

- `GlobalHost::new() -> Self` -- OTP-default duplicate-name behavior.
- `GlobalHost::new_allowing_multi_name() -> Self` -- opt into
  `global_multi_name_action = allow`.
- `GlobalHost::default()` -- same as `new`.
- `async fn register_name(&mut self, node: &Node, name: Term, pid: Pid) -> Result<(), GlobalHostError>`
- `fn unregister_name(&mut self, name: &Term)` -- synchronous; idempotent.
- `async fn whereis_name(&self, node: &Node, name: &Term) -> Option<Pid>`
- `async fn send(&self, node: &Node, name: &Term, message: Term) -> Result<(), GlobalHostError>`
- `fn registered_names(&self) -> Vec<Term>` -- synchronous.
- `fn registered_count(&self) -> usize` -- synchronous.

`GlobalHostError` is a type alias for
`erly_global_host_core::GlobalHostError<erly_node_tokio::NodeError>`.

See `docs/crates/erly-global-host-core.md` for full semantics (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, OTP references).

## Out of scope

All deferred / out-of-domain items live on `erly-global-host-core`. This
bridge declares no additional scope.

---

## Tests

`tests/registry.rs` mirrors the blocking sibling's coverage over a real
`erly-node-tokio` `Node` (subscribed mailboxes for liveness, dead-pid
overwrite, remote-pid routing, multi-name opt-in, non-atom term names,
`send` semantics). The cross-substrate behavioural proof lives in
`erly-global-host-core/tests/cross_substrate.rs`.

---

## Benchmarks

Deferred per ADR 0015 -- same trigger as `erly-global-host-core`.

---

## Open questions

None.
