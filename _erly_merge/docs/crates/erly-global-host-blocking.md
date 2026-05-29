# erly-global-host-blocking

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

**Purpose:** Local `global` name registry hosted by `erly-node-blocking`.
`GlobalHost` maintains a local name-to-pid registry in the style of OTP's
`global` module. It supports `register_name`, `unregister_name`, `whereis_name`,
and `send` on the local node.

Many consumers only need local registration; the cluster-wide lock-set protocol
(the mechanism that makes `global` cluster-consistent) is substantially heavier
and deferred.

---

## Scope

### In scope

- `GlobalHost::with_node(&mut Node) -> Result<Self, GlobalHostError>`
  -- constructs the host; the registry starts empty; no node interaction at
  construction time.
- `register_name(name: Atom, pid: Pid) -> Result<(), GlobalHostError>`
  -- add name -> pid to the local registry. Returns `AlreadyRegistered` if
  the name is already taken.
- `unregister_name(name: &Atom) -> Result<(), GlobalHostError>`
  -- remove a name. Returns `NotRegistered` if absent.
- `whereis_name(&self, node: &Node, name: &Atom) -> Option<Pid>`
  -- local lookup with liveness check: local pids are checked via
  `Node::is_process_alive`; dead local pids return `None` even if still
  in the registry. Remote pids are returned as-is. Returns `None` if the
  name is not registered.
- `send(node: &mut Node, name: &Atom, message: Term) -> Result<(), GlobalHostError>`
  -- send a message to the pid registered under `name`. Returns `NotRegistered`
  if the name is absent.
- `registered_names() -> Vec<Atom>` -- all locally-registered names.
- `registered_count() -> usize` -- number of registered names.
- `handle_node_events(&[NodeEvent], &mut Node) -> Result<(), GlobalHostError>`
  -- no-op at v0.1; the node's `GlobalStrategy::HonestStub` handles
  `GlobalProtocol` handshake messages.
- `GlobalHostError`: `Node`, `AlreadyRegistered`, `NotRegistered`,
  `PidAlreadyRegistered` (returned when the pid is already registered under
  a different name; mirrors OTP `global:register_name/2`'s `check_dupname`
  at `global.erl:452-482`).

### Out of scope

- **Cluster-wide lock-set protocol** (deferred; engineering-bounded): the full
  OTP `global` protocol maintains cluster-wide consistency via a distributed
  lock-set (`new_nodes`, `lock_set`, `async_del_name`, `async_del_lock`) with
  name-collision resolution. Implementing this requires: (a) `NodeEvent`
  extensions to expose `GlobalProtocol` phase data to the host, (b) per-node
  name-list exchange and collision detection, (c) the lock-set quorum logic
  (`global.erl:1148-1200`), and (d) version negotiation across OTP 23-29
  (the `global` protocol changed in OTP 23 with `Names_ext` and again in OTP
  25 with `data_publisher`). Engineering cost is substantial.
  Trigger: a consumer that needs cluster-wide name registration from a
  Rust-side `global` participant.
- **`global:register_name/3` with resolve function** (deferred): OTP allows a
  custom conflict-resolution function. Not available at v0.1 (local-only, no
  conflicts to resolve).
- **`global:trans/3,4`** (deferred): the `trans` global lock primitive. Requires
  the lock-set protocol above.
- **Monitor-based departure detection** (deferred; follows from cluster deferral):
  OTP's `global` monitors registered processes and unregisters them on exit.
  The local-only surface does not monitor processes; if a registered pid exits
  without an explicit `unregister_name` call, the name remains stale in the
  local registry. Trigger: cluster-wide protocol lands (brings monitoring with it).
- **`global:send/3` with resolver** (out-of-domain): OTP 23+ `send/3` with a
  custom resolver is not in scope for a local-only registry.
- **Thread ownership** (out-of-domain): the host does not own or spawn threads.

---

## Design notes

`GlobalHost` uses a `HashMap<Atom, Pid>` for O(1) lookup. No ETS equivalent
is needed at local scope.

The node should be configured with `GlobalStrategy::HonestStub` (the default)
so peer `global:sync` requests are replied to with "no names", which is
truthful for a local-only registry. `GlobalStrategy::Refuse` is also valid
if the consumer wants to decline cluster participation entirely.

---

## OTP compatibility

The `global` module wire protocol changed in OTP 23 (`Names_ext` added to the
`exchange` and `resolved` messages), OTP 25 (`data_publisher` integration), and
OTP 28 (various). The local-only surface at v0.1 is not wire-coupled to
these changes; the cluster-wide path (when implemented) will need version
negotiation.

---

## Benchmarks

Cold-path, "don't be embarrassing". HashMap operations for the local registry.
Deferred per ADR 0015; trigger: a consumer with a measured name-resolution
latency concern.

---

## Open questions

None.
