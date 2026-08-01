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
`global` module, and monitors every process it registers -- local or remote,
as OTP's `insert_global_name/6` monitors unconditionally -- so a holder that
exits without unregistering frees its name: OTP's `insert_global_name/6` /
`del_name/2` pairing. The host therefore owns a local pid and a mailbox -- allocated for it by `with_substrate`, or handed to
it by `with_pid` when the caller already owns the process the registry runs
as. The substrate is passed per operation that needs it (`register_name`,
`unregister_name`, `whereis_name`, `send`); `handle_event` and the
registry-inspection queries do not.

**Scope, precisely.** This is one node's slice of `global`: a name
registered here resolves here and nowhere else. Owning a mailbox does not
make it a cluster participant -- the mailbox exists solely to receive the
`DOWN`s for the host's own monitors. The cluster-wide lock-set protocol
stays out of scope (see *Out of scope* below).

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
  `GlobalHost<M>` plus `GlobalHostError`. No concrete-Node dependency.
  Registry state (the forward name -> registration map, its two reverse
  indexes, an `allow_multi_name` flag) plus the host's own pid and mailbox;
  the substrate is queried per operation that needs it.
- **`erly-global-host-blocking`** -- pins the mailbox type parameter to
  `erly_node_blocking::Mailbox` and supplies the drive-loop helper
  (`handle_mailbox_event`). The blocking node implements `NodeSubstrate`
  directly, so the registry methods need no wrapper.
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
- `GlobalHost<M>` -- `M` is the substrate's mailbox type (`Mailbox`,
  `AsyncMailbox`, `()` for a foreign stub). Every substrate-touching method
  is generic over an `S: NodeSubstrate<Mailbox = M>` acquired transiently at
  call time, so the host outlives a borrow-scoped guard while staying pinned
  to the runtime whose mailbox receives its `DOWN`s.
- `GlobalHost::with_substrate<S: NodeSubstrate<Mailbox = M>>(substrate: &mut S) -> Result<Self, GlobalHostError<S::Error>>`
  -- constructs the host with OTP-default duplicate-name behavior (reject a
  pid holding a second name; `global_multi_name_action = error`). Spawns the
  host's own local pid and mailbox; the registry starts empty. Returns
  `Substrate` if `spawn_local` fails.
- `GlobalHost::with_substrate_allowing_multi_name<S: NodeSubstrate<Mailbox = M>>(substrate: &mut S) -> Result<Self, GlobalHostError<S::Error>>`
  -- same, with the OTP `global_multi_name_action = allow` escape hatch: one
  pid may hold multiple names, each with its own monitor; `register_name`
  skips the dup-pid check (`global.erl:468-482`).
- `GlobalHost::with_pid(self_pid: Pid, mailbox: M) -> Self`
  -- constructs the host around a **pre-minted** pid and mailbox instead of
  spawning one. Infallible: nothing is taken from the substrate. Same
  OTP-default duplicate-name behavior, same empty registry.
- `GlobalHost::with_pid_allowing_multi_name(self_pid: Pid, mailbox: M) -> Self`
  -- the `global_multi_name_action = allow` counterpart, symmetric with the
  `with_substrate` pair.

**Which constructor.** `with_substrate` is the default and is right whenever
the substrate can really create a process: it spawns the pid, subscribes the
mailbox, and the two are consistent by construction. `with_pid` is for a
caller that *already owns* the process the registry should run as -- either
because the registry lives inside an existing scheduled process whose mailbox
the caller's drive loop already selects on, or because that substrate's
`spawn_local` only mints an identity and creates no process slot and no
mailbox, so a substrate-spawned pid would be a phantom. The distinction
matters because it is silent when got wrong: the host monitors from
`self_pid`, so if `self_pid`'s mailbox is not the one the caller drives, no
`MonitorDown` ever reaches `handle_event`, the DOWN-driven cleanup never
fires, and dead registrations accumulate for the host's lifetime with only
the read-side `where/1` gate on `whereis_name` still correct. Nothing fails
to compile and no error is returned.
- `self_pid() -> &Pid` -- the host's own local pid, the `from` of every
  monitor it takes.
- `mailbox() -> &mut M` -- the host's mailbox handle. A driver drains it and
  feeds each event to `handle_event`.
- `register_name<S: NodeSubstrate<Mailbox = M>>(substrate: &mut S, name: Term, pid: Pid) -> Result<(), GlobalHostError<S::Error>>`
  -- add name -> pid to the local registry. Returns `AlreadyRegistered` only
  if the name is taken by a *live* pid; a name whose registered LOCAL pid
  has died is treated as free and overwritten, mirroring OTP's
  `where(Name) =:= undefined` gate (`global.erl:454-456`,
  `global.erl:2070-2082`). Every registration is monitored, local pid or
  remote, as OTP's `insert_global_name/6` monitors unconditionally
  (`global.erl:2226-2232`). The overwrite path releases the stale entry's
  monitor, as OTP's `delete_global_name2/4` does
  (`global.erl:2298-2312`). Takes `&mut S` for the monitor and the liveness
  check. The duplicate-pid check is an O(1) reverse-index lookup, as OTP's
  `check_dupname/2` is an `ets:lookup` on `global_pid_names`
  (`global.erl:468-482`), and ignores stale entries for dead local pids.
  Returns `Substrate` if the `monitor` call fails.

  Registering an already-dead local pid is legal and leaves no stale row: a
  substrate answers a monitor on a dead pid with an immediate `noproc` DOWN
  (OTP `bif.c`'s `monitor` BIF), so the entry is deleted on the driver's next
  turn through `handle_event`. Until that turn the read path already hides it
  (`whereis_name` -> `None`, `send` -> `NotRegistered`), so `registered_count`
  / `registered_names` are the only surfaces that can see it.

  Monitoring a **remote** pid is a substrate operation, not a host one: the
  substrate sends `MONITOR_P` to the peer, turns the peer's `MONITOR_P_EXIT`
  into a `MonitorDown` in this host's mailbox, and synthesises
  `DOWN … noconnection` itself if the peer disconnects, so the host sees one
  event shape either way (`NodeSubstrate::monitor` declares pid targets "local
  or remote" for exactly this reason). Skipping it would strand the other half
  of the API: `is_process_alive` reports a remote pid as alive unconditionally,
  so the duplicate gate would read a remote registration as permanently held
  and only an explicit `unregister_name` could ever release it.
- `unregister_name<S: NodeSubstrate<Mailbox = M>>(substrate: &mut S, name: &Term)`
  -- remove a name and release its monitor. **Idempotent**: a no-op whether
  or not the name was registered, matching OTP `global:unregister_name/1`
  (`global.erl:484-500`); the `demonitor` is best-effort, keeping the method
  as total as OTP's. Callers needing to distinguish "was it registered?"
  call `whereis_name` first.
- `whereis_name<S: NodeSubstrate<Mailbox = M>>(&self, substrate: &S, name: &Term) -> Option<Pid>`
  -- local lookup with liveness check: local pids are checked via the
  substrate's `is_process_alive`; dead local pids return `None` even if
  still in the registry. Remote pids are returned as-is. Returns `None` if
  the name is not registered.
- `send<S: NodeSubstrate<Mailbox = M>>(substrate: &mut S, name: &Term, message: Term) -> Result<Pid, GlobalHostError<S::Error>>`
  -- send a message to the pid registered under `name`, returning the pid it
  was delivered to. Routes local vs remote via the substrate's
  `is_local_pid`. The returned pid matches OTP `global:send/2`, which ends
  `Pid ! Msg, Pid` (`global.erl:362-373`), so a caller never re-runs
  `whereis_name` after the send to learn the recipient. Returns
  `NotRegistered` if the name is absent OR its registered local pid is dead,
  mirroring OTP `send/2` exiting `{badarg, ...}` when `whereis_name/1`
  returns `undefined`; we do not silently route to a dead pid.
- `handle_event(event: SubstrateEvent)`
  -- the drive-loop entry point. `MonitorDown` deletes the registration the
  fired monitor guarded (OTP `handle_info({'DOWN', ...})` -> `del_name/2`,
  `global.erl:1652-1656`, `global.erl:2268-2279`); a ref that matches no
  current registration is ignored, as OTP's `del_name/2` `[]` branch is. All
  other variants are ignored -- this host runs no protocol of its own. Takes
  no substrate and cannot fail: deleting a registration touches nothing, and
  a fired monitor needs no `demonitor`.
- `registered_names() -> Vec<Term>` -- all locally-registered names (raw
  keys, including any whose local pid has died but whose `DOWN` the driver
  has not yet pumped).
- `registered_count() -> usize` -- number of registered names (raw count, on
  the same terms).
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

---

### Re-exports

Every workspace type this crate's public surface hands a caller is
nameable from the crate root, so nobody needs a second dependency to
spell something they were given (enforced by
`cargo xtask check-reexports`).

- `Term` (from `erly-etf`) -- the term type this crate's public signatures
  take and return.
- `NodeSubstrate`, `SubstrateEvent` (from `erly-node-substrate`) -- the
  substrate trait and event types this crate's public methods are generic
  over.
- `Atom`, `MonitorTarget`, `Pid`, `Ref` (from `erly-symbols`) -- the identity
  types this crate's public signatures take and return, plus the identity
  half of the substrate vocabulary below.
- `GenCallEnvelope`, `LinkTarget`, `SendTarget`, `SpawnOptions`,
  `SpawnResponse`, `TimerError` (from `erly-node-substrate`) -- the
  vocabulary `NodeSubstrate`'s own methods speak in. The trait is
  re-exported here as an *authoring* surface -- a bring-your-own-runtime
  caller writes `impl NodeSubstrate for MyNode` against this root -- so an
  implementor has to be able to spell every one of them.

## Design notes

`GlobalHost` uses a `HashMap<Term, Registration>` for O(1) lookup, keyed on
the full Erlang term so non-atom names (tuples, integers, ...) round-trip
faithfully. `erly_etf::Term` derives `Hash + Eq + Clone`, so it is a valid
map key. No ETS equivalent is needed at local scope.

### The three tables, and keeping them in step

The state mirrors OTP's, one Rust map per ETS shape:

| erly | OTP | purpose |
| --- | --- | --- |
| `registry: HashMap<Term, Registration>` | `global_names` row `{Name, Pid, Method, Ref}` (`global.erl:2229`) | the forward map; `Registration` carries the pid and the monitor `Ref`, which every registration has |
| `pid_to_names: HashMap<Pid, Vec<Term>>` | `global_pid_names` `{Pid, Name}` rows (`global.erl:2230`) | the duplicate-pid gate, an `ets:lookup` in OTP's `check_dupname/2` rather than a scan |
| `ref_to_name: HashMap<Ref, Term>` | `global_pid_names` `{Ref, Name}` rows (`global.erl:2231`) | resolves a fired monitor to its registration, OTP's `del_name/2` |

A reverse index that must stay consistent with the forward map at every
mutation point is a real bug class: drift in `ref_to_name` strands a
registration a `DOWN` can no longer reach -- the leak this design exists to
close -- and drift in `pid_to_names` makes the duplicate-pid gate answer for
a registration that is gone. Two disciplines guard it. First, exactly one
private method (`take_registration`) removes a registration, so no removal
path can update only some of the tables. Second, an
`indexes_mirror_registry()` invariant checker runs under `debug_assert!` at
every mutation site; it costs `O(N)`, so it never runs in a release build,
and the workspace's own tests are the guard. The same pattern ships in
`erly-pg-host-core` (`index_mirrors_groups`).

The name is cloned into each reverse index it appears in -- the price of the
indexes, and the same duplication OTP pays across its three ETS rows.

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
remote-pid / send plus the monitor-cleanup path (a monitor taken for every
registration, remote pids included; `MonitorDown` deletes the registration
and frees both reverse indexes, whether its reason is an ordinary exit, the
`noproc` a substrate answers a dead-pid monitor with, or the `noconnection`
it synthesises on peer disconnect; a stale or already-unregistered ref
deletes nothing; the overwrite path re-points the monitor row) over the
spike's
foreign `StubSubstrate` from `erly-node-substrate-conformance`. A
`with_pid` section repeats the cleanup path on the caller-supplied
construction path -- the host binds the pid it was handed and spawns
nothing, the monitors it takes carry that pid as their `from`, a
`MonitorDown` deletes the registration and frees the reverse
indexes, and the multi-name opt-in behaves the same -- because that path is
exactly where a silent "monitors go nowhere" regression would hide. The same
logic exercised here runs unchanged over a real `erly-node-blocking` /
`erly-node-tokio` `Node` -- see the bridge crates' `tests/registry.rs`.

Monitor release is asserted at this tier: `StubSubstrate` records what
`monitor` took (target and `from`) and drops the row on `demonitor`, so
`unregister_name` and the overwrite path are held to freeing the
substrate-side monitor, not merely the registry row. The bridge crates'
`tests/registry.rs` assert the same property through
`Node::_test_monitor_registry_len` against a real node -- a differential
across two independent registries, not a stand-in for a missing assertion.

The reverse-index invariant checker is itself tested: seeding a one-line
drift in `take_registration` (dropping either the `ref_to_name` removal or
the `pid_to_names` shrink) makes six of these tests fail on the
`debug_assert!`.

Differential oracle (ADR 0008): N/A at v0.1 -- local registry is in-memory
state with no wire format to differential against. The wire-format surface
-- `global` peer messages for cluster-wide synchronisation -- is
out-of-domain for this crate per the out-of-scope cluster-protocol entry;
if a future `erly-global-distributed` crate adds them, the oracle ships
there.

---

## Performance budget

Workload: local name registration / lookup / unregister on a
`HashMap<Term, Registration>` plus two reverse-index maps. Budget: cold-path
"don't be embarrassing" -- HashMap operations throughout; every mutation and
every gate is O(1) in the registry size, including the duplicate-pid check
(a reverse-index lookup, not a scan). No allocation on the read path beyond
what the key comparison requires; registration clones the name term into
each reverse index it appears in. Benchmarks deferred per ADR 0015; trigger:
a caller with a measured name-resolution latency concern.

---

## Runtime stance

Sans-io. Substrate-generic via `NodeSubstrate` (ADR 0034). HashMap-backed
local registry; no shared state, no thread-ownership model. The host owns a
mailbox but never waits on it: draining it is the caller's drive loop's job,
and `handle_event` is a synchronous, non-blocking state mutation.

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
  `with_substrate_allowing_multi_name` / `with_pid_allowing_multi_name`.
- Both construction paths: `with_substrate` (the substrate spawns the host's
  pid and mailbox) and `with_pid` (the caller supplies them), with identical
  monitor bookkeeping, `handle_event` behaviour, and reverse-index
  invariants -- nothing in the host assumes a substrate-minted pid.
- Monitor-based cleanup: a monitor per registration, local or remote
  (`global.erl:2226-2232`), released on unregister / overwrite
  (`global.erl:2298-2312`), and a `handle_event` `MonitorDown` arm that
  deletes the registration (`global.erl:1652-1656`, `global.erl:2268-2279`).
  No cap: OTP has none, and the bound is the monitor.
- Reverse indexes mirroring OTP's `global_pid_names` rows, with a
  `debug_assert!`-checked drift invariant at every mutation site.
- `GlobalHostError<E>` generic over substrate error.
- Cross-substrate suite over `StubSubstrate` (`tests/cross_substrate.rs`)
  covering the registry surface and the monitor-cleanup path.

---

## Open questions

None.
