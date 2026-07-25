# erly-global-host-core

Status: ready
Release: v0.1
Layer: 8

## What this crate is

The runtime-neutral, substrate-generic core of the `erly-global-host`
family: a local `global` name registry that gates register / lookup /
send on OTP `global:where/1` liveness and routes a `send` by
local/remote classification over any `NodeSubstrate`.

`GlobalHost` maintains a local name-to-pid registry in the style of OTP's
`global` module. It is a pure registry: it owns no pid, no mailbox, and no
self state beyond the name -> pid map. The substrate is passed per operation
that needs it (`register_name`, `whereis_name`, `send`); `unregister_name`
and the registry-inspection queries do not.

**Layer:** 8 (host tier; ADR 0031). Generic over `NodeSubstrate` (layer 6,
ADR 0034); depends additionally on `erly-symbols` (layer 1) and `erly-etf`
(layer 2). **Never bound to a concrete `erly-node`.**

**Dependencies:** `erly-node-substrate` (the `NodeSubstrate` seam -- this host
is generic over the substrate, never bound to a concrete `erly-node`; ADR
0034), `erly-symbols` (`Atom`, `Pid`), `erly-etf` (`Term`: the name key,
local-vs-remote routing classification). `thiserror` for the error derive.

## Why a `-core` crate (the family split)

The `erly-global-host` family ships as **three** crates:

- **`erly-global-host-core`** (this crate) -- the substrate-generic
  `GlobalHost` plus `GlobalHostError`. No concrete-Node dependency. Pure
  registry state (a `HashMap<Term, Pid>` plus an `allow_multi_name` flag);
  the substrate is queried per operation that needs it.
- **`erly-global-host-blocking`** -- thin re-export for `erly-node-blocking`
  callers (the blocking node implements `NodeSubstrate` directly, so the
  bridge needs no helpers).
- **`erly-global-host-tokio`** -- thin async bridge for `erly-node-tokio`:
  per-call methods acquire a `NodeSubstrateGuard` via
  `Node::substrate().await` and dispatch into this crate.

The split mirrors `erly-code-host-core`, `erly-supervisor-host-core`, and the
rest of the host fleet. ADR 0031 provides for `erly-<capability>-host-core`
"if the seam is load-bearing"; for the global host it is, for two reasons:

1. **No runtime-divergent dispatch.** The registry logic -- liveness gating,
   local/remote routing, multi-name policy, idempotent unregister -- is
   identical across runtimes. There is no per-runtime branch in the core.
2. **a BYO-substrate runtime consumes `-core` directly.** A BYO cooperative scheduler that
   implements `NodeSubstrate` links this crate directly, without pulling in
   `erly-node-blocking` or `erly-node-tokio`.

## Surface

### In scope

- **Names are arbitrary terms** (`Name :: term()` in OTP): the registry keys
  on `erly_etf::Term`, so atoms, tuples (`{shard, 17}`), integers, binaries,
  and lists are all legal names, matching `global.erl:399-401`. Callers
  wrapping an atom write `Term::Atom(name)`.
- `GlobalHost::new() -> Self`
  -- constructs the host with OTP-default duplicate-name behavior (reject a
  pid holding a second name; `global_multi_name_action = error`); the
  registry starts empty.
- `GlobalHost::new_allowing_multi_name() -> Self`
  -- constructs the host with the OTP `global_multi_name_action = allow`
  escape hatch: one pid may hold multiple names; `register_name` skips the
  dup-pid check (`global.erl:468-482`).
- `register_name<S: NodeSubstrate>(name: Term, pid: Pid, substrate: &S) -> Result<(), GlobalHostError<S::Error>>`
  -- add name -> pid to the local registry. Returns `AlreadyRegistered` only
  if the name is taken by a *live* pid; a name whose registered LOCAL pid
  has died is treated as free and overwritten, mirroring OTP's
  `where(Name) =:= undefined` gate (`global.erl:454-456`,
  `global.erl:2070-2082`). Takes `&S` for the liveness check
  (`is_process_alive`). The duplicate-pid check also ignores stale entries
  for dead local pids, matching OTP's eager cleanup of `global_pid_names`.
- `unregister_name(name: &Term)`
  -- remove a name. **Idempotent**: a no-op whether or not the name was
  registered, matching OTP `global:unregister_name/1`
  (`global.erl:484-500`). Takes no substrate (pure registry mutation);
  callers needing to distinguish "was it registered?" call `whereis_name`
  first.
- `whereis_name<S: NodeSubstrate>(&self, substrate: &S, name: &Term) -> Option<Pid>`
  -- local lookup with liveness check: local pids are checked via the
  substrate's `is_process_alive`; dead local pids return `None` even if
  still in the registry. Remote pids are returned as-is. Returns `None` if
  the name is not registered.
- `send<S: NodeSubstrate>(substrate: &mut S, name: &Term, message: Term) -> Result<Pid, GlobalHostError<S::Error>>`
  -- send a message to the pid registered under `name`, returning the pid it
  was delivered to. Routes local vs remote via the substrate's
  `is_local_pid`. The returned pid matches OTP `global:send/2`, which ends
  `Pid ! Msg, Pid` (`global.erl:362-373`), so a caller never re-runs
  `whereis_name` after the send to learn the recipient. Returns
  `NotRegistered` if the name is absent OR its registered local pid is dead,
  mirroring OTP `send/2` exiting `{badarg, ...}` when `whereis_name/1`
  returns `undefined`; we do not silently route to a dead pid.
- `registered_names() -> Vec<Term>` -- all locally-registered names (raw
  keys, including any whose local pid has since died).
- `registered_count() -> usize` -- number of registered names (raw count).
- `GlobalHostError<E>`: `Substrate(#[source] E)`, `AlreadyRegistered`,
  `NotRegistered` (send to an absent or dead name), `PidAlreadyRegistered`
  (returned when the pid is already registered under a different name and
  multi-name is not allowed; mirrors OTP `global:register_name/2`'s
  `check_dupname` at `global.erl:468-482`).

### Out of scope

#### Out of domain

- **`global:send/3` with resolver**: OTP 23+ `send/3` with a custom
  resolver is a function-dispatch indirection layer above the registry, not
  local-registry state. Not part of this crate's concern.
- **Thread ownership**: the host does not own or spawn threads. Thread-model
  concerns live at the `-blocking` / `-tokio` bridge tier, not in the
  substrate-generic core.

#### Deferred (with engineering reason)

- **Cluster-wide lock-set protocol**: the full OTP `global` protocol
  maintains cluster-wide consistency via a distributed lock-set
  (`new_nodes`, `lock_set`, `async_del_name`, `async_del_lock`) with
  name-collision resolution. Implementing this requires: (a) `NodeEvent`
  extensions to expose `GlobalProtocol` phase data to the host, (b)
  per-node name-list exchange and collision detection, (c) the lock-set
  quorum logic (`set_lock_on_nodes` / `check_replies`,
  `global.erl:1765-1795`), and (d) version negotiation across
  OTP 23-29 (the `global` protocol changed in OTP 23 with `Names_ext` and
  again in OTP 25 with `data_publisher`). Engineering cost is substantial;
  the four subsystems are each non-trivial and none has landed yet.
- **`global:register_name/3` with resolve function**: OTP allows a custom
  conflict-resolution function. Not available at v0.1 (local-only, no
  conflicts to resolve). Blocked on the cluster-wide lock-set protocol
  above (conflict resolution is only meaningful with cluster-wide state).
- **`global:trans/3,4`**: the `trans` global lock primitive. Requires the
  lock-set protocol above.
- **Monitor-based departure detection**: OTP's `global` monitors registered
  processes and *eagerly* unregisters them on exit. The local-only surface
  does not monitor processes, so a dead pid's entry is not eagerly removed.
  It is, however, handled *lazily* on the read/write paths exactly as OTP's
  `where/1` does: `whereis_name`/`send` skip a dead local pid (return
  `None` / `NotRegistered`), and `register_name` overwrites a name held by
  a dead local pid. The remaining gap versus OTP is purely the eager cleanup
  (`registered_count`/`registered_names` may include a since-dead entry
  until it is overwritten or unregistered). Blocked on the cluster-wide
  protocol, which brings the monitoring infrastructure with it.

---

## Design notes

`GlobalHost` uses a `HashMap<Term, Pid>` for O(1) lookup, keyed on the full
Erlang term so non-atom names (tuples, integers, ...) round-trip faithfully.
`erly_etf::Term` derives `Hash + Eq + Clone`, so it is a valid map key. No
ETS equivalent is needed at local scope.

### Creation-aware local-pid identity (vs OTP's name-only `node/1`)

OTP's `where/1` decides "is this pid local?" with `node(Pid) == node()`, the
node *name* atom only -- OTP cannot have two incarnations of the same node
alive at once to disambiguate by creation. erly's `NodeSubstrate::is_local_pid`
additionally compares the creation counter. This is correct here, not a
fidelity gap: within a single `Node` instance every local pid this crate
registers shares that Node's creation, so a "same node name, different
creation" pid (a previous incarnation) cannot arise through this crate's
API. The creation-aware test is strictly more precise -- a hand-fabricated
stale-incarnation pid is treated as remote (returned as-is, no false
liveness claim), exactly as OTP would treat a genuinely remote pid.

### Concrete-Node configuration (host-external)

A concrete node host running `erly-node-blocking` or `erly-node-tokio`
typically configures its `GlobalStrategy` so peer `global:sync` requests are
declined or answered with "no names" (truthful for a local-only registry).
That is a `NodeConfig` concern, not part of this crate's API; see the node
docs.

---

## OTP compatibility

The `global` module wire protocol changed in OTP 23 (`Names_ext` added to
the `exchange` and `resolved` messages), OTP 25 (`data_publisher`
integration), and OTP 28 (various). The local-only surface at v0.1 is not
wire-coupled to these changes; the cluster-wide path (when implemented)
will need version negotiation.

---

## Test strategy

`tests/cross_substrate.rs` runs register / whereis / dead-pid-overwrite /
remote-pid / send over the spike's foreign `StubSubstrate` from
`erly-node-substrate-conformance`. The same logic exercised here runs
unchanged over a real `erly-node-blocking` / `erly-node-tokio` `Node` -- see
the bridge crates' `tests/registry.rs`.

Differential oracle (ADR 0008): N/A at v0.1 -- local registry is in-memory
state with no wire format to differential against. The wire-format surface
-- `global` peer messages for cluster-wide synchronisation -- is
out-of-domain for this crate per the out-of-scope cluster-protocol entry;
if a future `erly-global-distributed` crate adds them, the oracle ships
there.

---

## Performance budget

Workload: local name registration / lookup / unregister on a
`HashMap<Term, Pid>`. Budget: cold-path "don't be embarrassing" -- HashMap
operations; no allocation on the hot read path beyond what the key comparison
requires. Benchmarks deferred per ADR 0015; trigger: a caller with a
measured name-resolution latency concern.

---

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034). HashMap-backed
local registry; no shared state, no thread-ownership model.

---

## Definition of done

- Full local global registry surface (`Term`-keyed names: atoms, tuples,
  integers, ...) matching `global.erl:399-401`.
- OTP `where/1` liveness-aware `register_name`: overwrites stale entry whose
  local pid is dead (`global.erl:454-456`, `global.erl:2070-2082`).
- `whereis_name` / `send`: return `None` / `NotRegistered` for a dead local
  pid.
- Idempotent `unregister_name` matching `global:unregister_name/1`
  (`global.erl:484-500`).
- Local/remote `send` routing via `is_local_pid`, returning the recipient pid
  as OTP `global:send/2` does (`global.erl:362-373`).
- `global_multi_name_action = allow` escape hatch via
  `new_allowing_multi_name`.
- `GlobalHostError<E>` generic over substrate error.
- 8-test cross-substrate suite over `StubSubstrate`
  (`tests/cross_substrate.rs`).

---

## Open questions

None.
