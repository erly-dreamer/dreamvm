# rizer-global-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `rizer-node-tokio` at layer 7; ADR 0031)

**Purpose:** Async counterpart of `rizer-global-host-blocking`. `GlobalHost`
maintains a local name-to-pid registry in the style of OTP's `global` module.
Supports `register_name`, `unregister_name`, `whereis_name`, and `send` on the
local node.

---

## Scope

### In scope

- `GlobalHost::new() -> Self` -- stateless constructor.
- `GlobalHost::default() -> Self` -- Default impl.
- `register_name(name: Atom, pid: Pid) -> Result<(), GlobalHostError>`
  -- local registration. Returns `AlreadyRegistered` if taken.
- `unregister_name(name: &Atom) -> Result<(), GlobalHostError>`
  -- remove a name. Returns `NotRegistered` if absent.
- `whereis_name(name: &Atom) -> Option<&Pid>` -- local lookup.
- `send(node: &Node, name: &Atom, message: Term) -> Result<(), GlobalHostError>` (async)
  -- send to a locally-registered pid via the tokio node.
- `registered_names() -> Vec<Atom>` -- all locally-registered names.
- `registered_count() -> usize` -- number of registered names.
- `GlobalHostError`: `Node`, `AlreadyRegistered`, `NotRegistered`.

### Out of scope

- **Cluster-wide lock-set protocol** (deferred): same reasoning as
  `rizer-global-host-blocking`; see that crate's Out-of-scope for the
  engineering detail and trigger.
- **Monitor-based departure detection** (deferred): same as blocking sibling.
- **`global:trans/3,4`** (deferred): lock primitive requires cluster protocol.
- **Thread ownership** (out-of-domain): the host does not own or spawn tasks.

---

## Design notes

`GlobalHost` is `!` node-bound at construction: `new()` takes no `&Node`
because the registry is pure in-memory state. The `send` method takes `&Node`
as an argument because it performs an async node operation.

The tokio node's `GlobalStrategy` is not exposed in `NodeConfig` at v0.1;
the node silently drops `global` protocol messages. This is acceptable for
a local-only registry.

---

## OTP compatibility

Same as `rizer-global-host-blocking`.

---

## Benchmarks

Deferred per ADR 0015; same trigger as `rizer-global-host-blocking`.

---

## Open questions

None.
