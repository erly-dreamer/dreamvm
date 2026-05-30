# erly-global-host-tokio

**Status:** anticipated (Wave 9 of the concurrency buildout)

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
>
> **Retrofit (already-built crate).** This host already landed bound to a
> concrete Node. It is one of the already-built hosts ADR 0034 names for
> re-targeting onto `NodeSubstrate` as part of the Wave-5-prerequisite
> seam work; the re-target is mechanical (lift the `&Node` calls onto
> `&mut impl NodeSubstrate`) and must land before the `ready` flip.

**Purpose:** Async counterpart of `erly-global-host-blocking`. `GlobalHost`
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
- `whereis_name(&self, node: &Node, name: &Atom) -> Option<Pid>` (async)
  -- local lookup with liveness check (OTP `global:where/1`,
  `global.erl:2070-2082`): local pids are checked via
  `Node::is_process_alive`; dead local pids return `None` even if still
  in the registry. Remote pids are returned as-is. Returns `None` if the
  name is not registered.
- `send(node: &Node, name: &Atom, message: Term) -> Result<(), GlobalHostError>` (async)
  -- send to a registered pid via the tokio node. Local-vs-remote routing
  uses `Node::is_local_pid` (creation-aware): a pid with this node's name
  but a stale creation routes via distribution.
- `registered_names() -> Vec<Atom>` -- all locally-registered names.
- `registered_count() -> usize` -- number of registered names.
- `GlobalHostError`: `Node`, `AlreadyRegistered`, `NotRegistered`.

### Out of scope

- **Cluster-wide lock-set protocol** (deferred): same reasoning as
  `erly-global-host-blocking`; see that crate's Out-of-scope for the
  engineering detail and trigger.
- **Monitor-based departure detection** (deferred): same as blocking sibling.
- **`global:trans/3,4`** (deferred): lock primitive requires cluster protocol.
- **Thread ownership** (out-of-domain): the host does not own or spawn tasks.

---

## Design notes

`GlobalHost` is `!` node-bound at construction: `new()` takes no `&Node`
because the registry is pure in-memory state. The `send` and `whereis_name`
methods take `&Node` as an argument because they perform async node
operations (`send` routes a message; `whereis_name` runs the local-pid
liveness check).

The tokio node's `GlobalStrategy` is not exposed in `NodeConfig` at v0.1;
the node silently drops `global` protocol messages. This is acceptable for
a local-only registry.

---

## OTP compatibility

Same as `erly-global-host-blocking`.

---

## Benchmarks

Deferred per ADR 0015; same trigger as `erly-global-host-blocking`.

---

## Open questions

None.
