# erly-global-host-blocking

Status: ready
Release: v0.1
Layer: 8

## What this crate is

Thin blocking-runtime bridge for `erly-global-host-core`: re-exports
`GlobalHost` / `GlobalHostError` for callers pairing the
substrate-generic local global registry with `erly-node-blocking`.

**Layer:** 8 (depends on `erly-global-host-core` at layer 8, same-layer DAG
per ADR 0009; pairs with `erly-node-blocking` at layer 7 in tests).

**Dependencies:** `erly-global-host-core` (the substrate-generic host).
Test-only: `erly-node-blocking`, `erly-epmd-blocking`, `erly-etf`,
`erly-symbols`.

## Why a thin bridge

The blocking node implements `NodeSubstrate` directly (ADR 0034), so every
method on `erly_global_host_core::GlobalHost` -- which already accepts
`&S: NodeSubstrate` or `&mut S` -- composes against an
`erly_node_blocking::Node` with no wrapping. This crate exists as the
discoverable name a caller pairing the registry with the blocking node
reaches for, and so that future bridge-side helpers (if any are ever needed)
have a home. There is no per-call shim today.

## Surface

`pub use erly_global_host_core::GlobalHost;` re-exports the full
substrate-generic surface (`new`, `new_allowing_multi_name`, `register_name`,
`unregister_name`, `whereis_name`, `send`, `registered_names`,
`registered_count`). `GlobalHostError` is a type alias specialising the
core's generic error to the blocking node's substrate:
`pub type GlobalHostError = CoreError<erly_node_blocking::NodeError>;`
(where `CoreError` is the re-exported
`erly_global_host_core::GlobalHostError`). For callers,
`S = erly_node_blocking::Node`.

See `docs/crates/erly-global-host-core.md` for full scope (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, OTP references).

## Out of scope

All deferred and out-of-domain items live on `erly-global-host-core`:

### Out of domain

- `global:send/3` with resolver (function-dispatch indirection layer, not
  local-registry state).
- Thread ownership (this bridge is a re-export; thread concerns are the
  caller's).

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
overwrite, remote-pid routing, multi-name opt-in, non-atom term names).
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

Inherits from `erly-global-host-core`: cold-path HashMap ops; no
bridge-introduced overhead. Benchmarks deferred per ADR 0015; trigger: a
caller with a measured name-resolution latency concern.

---

## Runtime stance

Blocking bridge -- pure re-export over `erly-global-host-core`. Pairs with
`erly-node-blocking` (which implements `NodeSubstrate` directly per ADR
0034).

---

## Definition of done

- Re-export bridge: `pub use erly_global_host_core::{GlobalHost,
  GlobalHostError}` exposing the full substrate-generic surface.
- 22 real-Node tests covering liveness gating, dead-pid overwrite, remote
  routing, multi-name opt-in, and non-atom term names
  (`tests/registry.rs`).

---

## Open questions

None.
