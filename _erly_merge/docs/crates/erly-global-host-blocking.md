# erly-global-host-blocking

**Status:** ready candidate. Thin blocking-runtime bridge for
`erly-global-host-core`: re-exports `GlobalHost` / `GlobalHostError` for
consumers pairing the substrate-generic local global registry with
`erly-node-blocking`.

Note: the `ready` flip will be made coherently across the host fleet in the
release-readiness pass -- not here. Status stays `ready candidate` until
that walk lands.

**Layer:** 8 (depends on `erly-global-host-core` at layer 8, same-layer DAG
per ADR 0009; pairs with `erly-node-blocking` at layer 7 in tests).

**Dependencies:** `erly-global-host-core` (the substrate-generic host).
Test-only: `erly-node-blocking`, `erly-epmd-blocking`, `erly-etf`,
`erly-symbols`.

## Why a thin bridge

The blocking node implements `NodeSubstrate` directly (ADR 0035), so every
method on `erly_global_host_core::GlobalHost` -- which already accepts
`&S: NodeSubstrate` or `&mut S` -- composes against an
`erly_node_blocking::Node` with no wrapping. This crate exists as the
discoverable name a consumer pairing the registry with the blocking node
reaches for, and so that future bridge-side helpers (if any are ever needed)
have a home. There is no per-call shim today.

## Surface

`pub use erly_global_host_core::{GlobalHost, GlobalHostError};` -- the full
substrate-generic surface (`new`, `new_allowing_multi_name`, `register_name`,
`unregister_name`, `whereis_name`, `send`, `registered_names`,
`registered_count`). For consumers, `S = erly_node_blocking::Node`, so
`GlobalHostError<NodeError>` is what the error path surfaces.

See `docs/crates/erly-global-host-core.md` for full scope (names,
liveness-gated register / whereis, idempotent unregister, local/remote send
routing, multi-name opt-in, OTP references).

## Out of scope

All deferred / out-of-domain items live on `erly-global-host-core` -- the
cluster-wide lock-set protocol, monitor-based departure detection,
`global:trans/3,4`, `global:send/3` with resolver, and thread ownership.
This bridge declares no additional scope.

---

## Concrete-Node configuration

The blocking node should be configured with
`GlobalStrategy::HonestStub` (the default) so peer `global:sync` requests
are replied to with "no names", which is truthful for a local-only
registry. `GlobalStrategy::Refuse` is also valid if the consumer wants to
decline cluster participation entirely.

---

## Tests

`tests/registry.rs` exercises the full registry surface over a real
`erly-node-blocking` `Node` (subscribed mailboxes for liveness, dead-pid
overwrite, remote-pid routing, multi-name opt-in, non-atom term names).
The cross-substrate behavioural proof lives in
`erly-global-host-core/tests/cross_substrate.rs`.

---

## Benchmarks

Deferred per ADR 0015 -- same trigger as `erly-global-host-core` (a
consumer with a measured name-resolution latency concern).

---

## Open questions

None.
