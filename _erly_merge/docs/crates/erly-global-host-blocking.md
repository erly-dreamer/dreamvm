# erly-global-host-blocking

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.
>
> **Retrofit -- DONE.** This host was re-targeted onto `NodeSubstrate`. It is
> the **first host to drive a seam extension**: the local registry gates
> registration / lookup / send on OTP `global:where/1` liveness and routes a
> `send` by local/remote classification, neither of which composes from the
> existing trait ops nor (unlike pg) derives from a host-owned self pid -- the
> global host holds none, it is a pure registry. The retrofit added two
> read-only node-state queries to `NodeSubstrate`: `is_process_alive` and
> `is_local_pid` (recorded in the `erly-node-substrate` extension log).
> Construction needs no substrate, so `with_node` became `new` /
> `new_allowing_multi_name`; the host now depends on `erly-node-blocking` only
> in tests. Cross-substrate proof: `tests/cross_substrate.rs` runs register /
> whereis / dead-pid-overwrite / remote-pid / send over the spike's foreign
> `StubSubstrate`.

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

- **Names are arbitrary terms** (`Name :: term()` in OTP): the registry keys on
  `erly_etf::Term`, so atoms, tuples (`{shard, 17}`), integers, binaries, and
  lists are all legal names, matching `global.erl:399-401`. Callers wrapping an
  atom write `Term::Atom(name)`.
- `GlobalHost::new() -> Self`
  -- constructs the host with OTP-default duplicate-name behavior (reject a pid
  holding a second name; `global_multi_name_action = error`); the registry
  starts empty. No substrate needed -- the host is a pure registry, queried by
  the per-operation liveness / routing calls.
- `GlobalHost::new_allowing_multi_name() -> Self`
  -- constructs the host with the OTP `global_multi_name_action = allow` escape
  hatch: one pid may hold multiple names; `register_name` skips the dup-pid
  check (`global.erl:468-482`).
- `register_name<S: NodeSubstrate>(name: Term, pid: Pid, substrate: &S) -> Result<(), GlobalHostError<S::Error>>`
  -- add name -> pid to the local registry. Returns `AlreadyRegistered` only if
  the name is taken by a *live* pid; a name whose registered LOCAL pid has died
  is treated as free and overwritten, mirroring OTP's `where(Name) =:= undefined`
  gate (`global.erl:454-456`, `global.erl:2070-2082`). Takes `&S` for the
  liveness check (`is_process_alive`).
- `unregister_name(name: &Term)`
  -- remove a name. **Idempotent**: a no-op whether or not the name was
  registered, matching OTP `global:unregister_name/1` (`global.erl:484-500`).
  Takes no substrate (pure registry mutation); callers needing to distinguish
  "was it registered?" call `whereis_name` first.
- `whereis_name<S: NodeSubstrate>(&self, substrate: &S, name: &Term) -> Option<Pid>`
  -- local lookup with liveness check: local pids are checked via the
  substrate's `is_process_alive`; dead local pids return `None` even if still
  in the registry. Remote pids are returned as-is. Returns `None` if the
  name is not registered.
- `send<S: NodeSubstrate>(substrate: &mut S, name: &Term, message: Term) -> Result<(), GlobalHostError<S::Error>>`
  -- send a message to the pid registered under `name`. Routes local vs remote
  via the substrate's `is_local_pid`. Returns `NotRegistered` if the name is
  absent OR its registered local pid is dead, mirroring OTP `send/2` exiting
  `{badarg, ...}` when `whereis_name/1` returns `undefined`
  (`global.erl:360-373`); we do not silently route to a dead pid.
- `registered_names() -> Vec<Term>` -- all locally-registered names (raw keys,
  including any whose local pid has since died).
- `registered_count() -> usize` -- number of registered names (raw count).
- `GlobalHostError<E>`: `Substrate(#[source] E)`, `AlreadyRegistered`,
  `NotRegistered` (send to an absent or dead name), `PidAlreadyRegistered`
  (returned when the pid is already registered under a different name and
  multi-name is not allowed; mirrors OTP `global:register_name/2`'s
  `check_dupname` at `global.erl:468-482`).

The earlier no-op `handle_node_events(&[NodeEvent], &mut Node)` was dropped in
the seam retrofit: it took concrete `erly-node-blocking` types and did nothing
(the node's own `GlobalStrategy` answers peer `global:sync`, not the host).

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
  OTP's `global` monitors registered processes and *eagerly* unregisters them on
  exit. The local-only surface does not monitor processes, so a dead pid's entry
  is not eagerly removed. It is, however, handled *lazily* on the read/write
  paths exactly as OTP's `where/1` does: `whereis_name`/`send` skip a dead local
  pid (return `None` / `NotRegistered`), and `register_name` overwrites a name
  held by a dead local pid. The remaining gap versus OTP is purely the eager
  cleanup (`registered_count`/`registered_names` may include a since-dead entry
  until it is overwritten or unregistered). Trigger: cluster-wide protocol lands
  (brings monitoring with it).
- **`global:send/3` with resolver** (out-of-domain): OTP 23+ `send/3` with a
  custom resolver is not in scope for a local-only registry.
- **Thread ownership** (out-of-domain): the host does not own or spawn threads.

---

## Design notes

`GlobalHost` uses a `HashMap<Term, Pid>` for O(1) lookup, keyed on the full
Erlang term so non-atom names (tuples, integers, ...) round-trip faithfully.
`erly_etf::Term` derives `Hash + Eq + Clone`, so it is a valid map key. No ETS
equivalent is needed at local scope.

The node should be configured with `GlobalStrategy::HonestStub` (the default)
so peer `global:sync` requests are replied to with "no names", which is
truthful for a local-only registry. `GlobalStrategy::Refuse` is also valid
if the consumer wants to decline cluster participation entirely.

### Creation-aware local-pid identity (vs OTP's name-only `node/1`)

OTP's `where/1` decides "is this pid local?" with `node(Pid) == node()`, the
node *name* atom only -- OTP cannot have two incarnations of the same node alive
at once to disambiguate by creation. erly's `Node::is_local_pid` additionally
compares the creation counter. This is correct here, not a fidelity gap: within
a single `Node` instance every local pid this crate registers shares that Node's
creation, so a "same node name, different creation" pid (a previous incarnation)
cannot arise through this crate's API. The creation-aware test is strictly more
precise -- a hand-fabricated stale-incarnation pid is treated as remote (returned
as-is, no false liveness claim), exactly as OTP would treat a genuinely remote
pid. `erly-node-blocking`'s `is_local_pid` is therefore left unchanged.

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
