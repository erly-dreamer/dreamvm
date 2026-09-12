# dreamvm-bif-pg

Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface for OTP's `:pg` (process groups) module,
consuming `erly-pg-tokio` for the pg query protocol. At v0.4 the scope is
client-side, read-only: DREAM queries pg groups hosted on a C BEAM peer.

## Scope confirmation (v0.4 buildout)

**Client-only against a C BEAM pg host is the correct v0.4 scope.**

The read-only BIFs (`which_groups`, `get_members`, `get_local_members`) map
directly to `erly-pg-tokio`'s `PgClient` RPC surface.

`pg:join`, `pg:leave`, `pg:monitor`, `pg:demonitor` **require a local pg
scope process** on the DREAM node. OTP's `pg:join/3` calls
`ensure_local(PidOrPids)` (which rejects non-local pids with
`error:{nolocal, Pid}`) and
then dispatches to `data_publisher:update/2` on the local scope server
(`pg.erl` lines 236-238). This is a local operation, NOT an RPC to the
remote host. DREAM cannot implement these without hosting a local pg scope
process, which is the v0.5 host-side scope work. The deferral is principled,
not a "we'll get to it later" deferral.

## Scope (v0.4 deliverable, shipped)

### BIFs shipped

- `pg:which_groups/1`: list non-empty groups in a scope (RPC to C BEAM).
- `pg:get_members/2`: list all pids in a group across the cluster (RPC).
- `pg:get_local_members/2`: list pids on the peer node in a group (RPC).

These cover Phoenix.PubSub's pg-based broadcast membership query surface.

### Architecture

- `PgScope`: shares `PgClient<DistConnection>` through an `Arc` and exposes
  async query methods. The erly client task exclusively owns the mutable
  distribution adapter and RPC correlation state; each caller receives its
  own reply channel. Concurrent reads can therefore remain in flight on one
  connection without an outer mutex holding them behind a network round trip.
- `PgBifDispatch` (default composition): stateful dispatch table holding `Arc<PgScope>` and
  `Arc<AtomTable>`. Exposes `lookup(module, fn, arity) -> Option<PgBifId>`
  and `dispatch(id, args) -> Result<NativeOutcome, Exception>`. Wait-bearing
  RPCs park the calling process through the shared native-trap seam.
- `PgHostBifDispatch` (default composition): the local-host dispatch table. Its task-owned mutable
  state is reached through the host command lane, so `dispatch` takes `&self`
  and one table can be shared by concurrent scheduler workers without an
  exclusive wrapper lock.
- `term_conv` (default composition): pg BIF argument and result conversion. Group names route
  through the canonical `dreamvm_etf::dream_to_etf` /
  `dreamvm_etf::etf_to_dream_in_domain` rather than a crate-local converter:
  OTP's `-type group() :: term().` is unguarded, so every term DREAM can
  serialise is a legal group name, including funs and native records. The
  canonical pair also walks compound terms on an explicit worklist instead of
  the Rust call stack, and emits OTP's canonical wire shape for small integers
  so a locally minted group name and the same name decoded from a peer are the
  same `erly_etf::Term` (the pg host keys its group table by that term).
- `error`: `PgBifError` type; a non-atom Scope maps to `badarg`,
  `join/3` / `leave/3` PidOrPids guard misses to `function_clause`, non-local
  pids / non-pid list elements to `error:{nolocal, Bad}`, an unclassifiable
  host identity and client errors to `error:{pg_error, Msg}`. A group with no
  ETF encoding raises `badarg` from the mutating BIFs and answers `[]` from
  the read-only ones (see the `group()` note under Notes).

### Design note: why not `BIF_REGISTRY` / `BifFn` (ADR 0003 permanent exemption)

The `BifFn` function-pointer pattern (from `dreamvm-error`) used by
`dreamvm-bif-erlang`, `dreamvm-bif-crypto`, and `dreamvm-bif-lists` is for
**stateless** BIFs. The pg BIFs are backed by live async infrastructure
(`PgScope` holds a `PgClient`; `PgHostBifDispatch` holds a `PgHostHandle`).
`PgBifDispatch` / `PgHostBifDispatch` are the default composition's
struct-based dispatch tables that carry that state. Stateless BIFs use
`BifFn` pointers; stateful / network BIFs use struct-dispatch. The selected
term composition excludes those legacy `Term` tables entirely. Its lexical
provider retains the same live host and publishes the trap through
`NativeOutcome::TrapFuture`.

This exemption from ADR 0003 is **permanent** (ADR 0003 amendment, commit
`c4d9d4e`, 2026-06-04). Forcing pg into the free-function shim model would
require pushing the live infrastructure into a thread-local or global:
the inverse of the scheduler-on-its-own-thread direction. The 5 hand-rolled BIF
crates that completed the `#[bif]` migration (asn1, crypto, file, ssl, inet) all
use the free-function model; pg is the single principled holdout. See
`docs/decisions/0003-bif-macro-discipline.md`.

### Test approach

The client surface (v0.4) uses `MockAsyncAdapter` from `erly-otp-harness`
to drive `PgClient` through the BIF term-conversion wiring without a live
C BEAM peer (`tests/bif_dispatch.rs`). The host surface (v0.5) drives
`PgHostBifDispatch` against a *real* supervised pg host (a spawned
`PgHostHandle`: no mocking of the host, `tests/host_bif_dispatch.rs`).
Across the suite the coverage is:
- `extract_scope_atom` / `extract_pids` / `extract_ref` arg extraction
- `dream_to_etf_group` DREAM -> ETF group encode (atom, binary, integer, float,
  bigint, ref, port, map, list, tuple, complete local fun; the shapes with no
  faithful encoding raise)
- `dream_to_etf_group_for_read` answers `None` for those shapes so the
  read-only BIFs return `[]`
- `etf_to_dream_group` ETF -> DREAM group decode, symmetric with encode
  (round-trips map and port keys)
- `etf_pids_to_dream_list` / `etf_groups_to_dream_list` result conversion
- host `join/leave/monitor_scope/monitor/demonitor/get_members/
  get_local_members/which_groups` against the real host
- task-owned subscriber cleanup, including a monitor whose reply completion
  was dropped before the caller observed its reference
- `PgBifError` -> `Exception` mapping (error classes + reason atoms)

`tests/oracle.rs` loads the committed `tests/oracles/pg_oracle.toml` and
asserts every entry against the live host (and the client mock for the lone
standalone-pg badarg entry) entry-by-entry, per ADR 0008.

Real integration against a live C BEAM peer (Option A) is the residual gap:
the `erly-pg-tokio` client is already tested against the real OTP wire in its
own integration tests, so `dreamvm-bif-pg`'s responsibility is the
DREAM-term-conversion and dispatch wiring covered here.

## Host-side pg BIFs (v0.5, shipped)

The v0.4 deferral of the mutating BIFs is **lifted at v0.5**: DREAM now hosts a
local pg scope process (`dreamvm-host-runtime`'s supervised
`erly-pg-host-core` task, one registry per scope on its own resident DREAM
process), so the local operations OTP's `pg` keeps node-local are
implementable. The host-side surface lives in
`host_dispatch::PgHostBifDispatch`, backed by a `PgHostHandle` and the atom
table (kept separate from the client
`PgBifDispatch<A>` so the v0.4 client surface stays untouched and no adapter
generic threads through the host path).

`PgHostBifDispatch` derives its VM identity authority from the host handle.
Callers cannot supply a second domain that might disagree about which pids are
local. The handle itself is created only after distribution activation and is
bound to the exact node name and creation for its lifetime; a distribution
restart requires a new host and dispatch rather than rebinding stale scope
state.

### BIFs shipped (host-side)

- `pg:join/3` (Scope, Group, Pid | [Pid]): add local pid(s) via a single
  atomic `PgHost::join_many`. A non-pid/non-list arg misses the join/3 head
  guard -> `error:function_clause`; the FIRST element (in list order) that is
  non-pid OR non-local -> `error:{nolocal, Bad}`, matching OTP `ensure_local/1`'s
  `lists:foreach` first-failure reporting. A follow-up correctness pass fixed
  these reasons (they were
  `badarg`). The BIF validates locality itself, in list order, against the node
  identity held by `PgHostBifDispatch` (so the `Bad` element matches OTP even
  when a non-local pid precedes a non-pid); the host's `ensure_local` is a
  redundant defense whose typed `HostRuntimeError::PidNotLocal { pid }` still
  maps to `{nolocal, Pid}`.
- `pg:leave/3`: remove local pid(s) via a single atomic `PgHost::leave_many`;
  returns `ok` or `not_joined` (OTP list-path semantics: `not_joined` only when
  NONE of the pids were members). Same `function_clause` / `{nolocal, Bad}`
  argument-validation classes as `join/3`. Locality is decided by the shared
  VM identity domain rather than by comparing node-name text, so a wire-shaped
  pid cannot impersonate a VM-owned pid merely by carrying the same node name.
- `pg:monitor_scope/1`: subscribe to every group; returns `{Ref, #{Group =>
  [Pid]}}`.
- `pg:monitor/2`: subscribe to one group; returns `{Ref, [Pid]}`.
- `pg:demonitor/2`: cancel a subscription; always returns `ok` (OTP 29
  idempotent shape: `data_publisher:unsubscribe/2` then `flush/1`, both `ok`).
- `pg:get_members/2` / `get_local_members/2` / `which_groups/1` (host-backed):
  return the **merged overlay** (local + every connected peer's
  contribution), which is what OTP's `get_members` reflects.

### Cross-node wiring

Each pg scope is a real process in the scheduler's `ResidentStore`, and
cross-node sync rides over DREAM's distribution as a REG_SEND to the scope
name on the peer:

- **Scope registration + `enable_peer_broadcast`:** creating a scope spawns its
  resident process through the scheduler's child-spawn lane and binds the scope
  name to that pid; `PgHostHandle::enable_peer_broadcast` then flips the scope
  into broadcast mode. The registry, its `DreamSubstrateTx`, and its monitors
  are all built around that one pid, per scope and never shared: the substrate
  stamps its recorded self-pid on every outbound protocol send, so a shared one
  would collapse two scopes into one peer identity on the far side.
- **Inbound:** an inbound REG_SEND to the scope name is resolved by
  `dreamvm_distribution::router` to the scope's resident process and delivered
  to its mailbox; the scheduler drives that process, which forwards the term to
  the host task for `PgHost::handle_peer_message` (the discover / local_data /
  update state machine). Proven end to end in
  `dreamvm-node/tests/pg_host_wiring.rs`.
- **Outbound:** the scope's own `discover`, `local_data`, and `update` sends
  are `HostOp::Send` values with a remote `SendDest`. They enter the same
  registered-name distribution queue a BEAM `!` uses, sent from the scope's
  resident pid. Selected mode retains one bounded FIFO head while it builds
  and installs the REG_SEND frame; capacity and backpressure retry the exact
  source, while peer loss retires an uninstalled fire-and-forget send without
  replay. The two-node convergence test exercises this production route.
- **Peer lifecycle:** `DreamNode` (L9) owns an optional `PgHostHandle` and
  drives `peer_connected` on dial/accept and `peer_disconnected` on nodedown
  (the nodedown seam), downward L9 -> L8.

### Two-live-DREAM-node convergence (closed, ERLY-4)

The full cross-node round-trip (a pid joined to a group on node A appears in
node B's `get_members` over the wire, and vice versa) is proven by the
load-bearing two-node test `dreamvm-node/tests/pg_cross_node_convergence.rs`
(real private EPMD, real dist, two real `DreamNode`s each hosting a real
`erly-pg-host-core` `PgHost`, no mocking). It covers both convergence paths:
join-then-connect (the host's `local_data` snapshot reply to a peer's discover)
and connect-then-join (the incremental `update` delta broadcast). The 3-node
acceptance harness (Phoenix.PubSub + Presence) builds on this closed loop.

The cross-node convergence oracle currently pairs two DREAM nodes. The pinned
OTP differential exercises the real `pg.beam` local subscription and demonitor
lifecycle, but there is not yet a cross-node DREAM-to-C-BEAM pg convergence
differential. That is an evidence gap, not transport authority: selected PG
continues to use the ordinary prepared REG_SEND FIFO.

### Selected lexical provider

The selected term-heap runtime registers the external host arities for
`join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`,
`get_members/2`, `get_local_members/2`, and `which_groups/1`. OTP's real
`pg.beam` remains loaded and owns its convenience wrappers. A distributed VM
installs one concrete host only after its listener or dynamic remote-shell
connection has established the final node identity, and before a boot script
or application can call `pg`. A standalone VM has no synthetic node identity
and installs no host; the selected registrations return `NotHandled` before
reading arguments so the bytecode implementation remains authoritative.

An arbitrary `group()` is detached only under the caller's complete running
root inventory. The host request becomes visible after the caller's trap is
durable, and a result is built only in the destination resident. Membership
notifications retain FIFO order across publication retry. `demonitor/2`
finishes host unsubscribe, removes queued notifications for the exact
reference, and only then publishes `ok`. Process exit reports subscriber death
before member death to the same installed host.

### Notes

- **`group()` is every term, and the read BIFs never raise.** OTP declares
  `-type group() :: term().` and guards the group argument nowhere:
  `join/3` accepts a fun or a reference as a group name, and `get_members/2` /
  `get_local_members/2` wrap their whole ETS read in `catch error:badarg -> []`
  (`pg.erl`), so no argument shape raises out of them. DREAM therefore encodes
  group names with the canonical converter rather than a narrower local one,
  and answers `[]` from the two read BIFs for the residual shapes that have no
  faithful ETF encoding (resources, the `NonValue` sentinel, binary match
  contexts, non-finite floats, and a local closure that lost its module MD5 or
  creator pid). `[]` is also the true answer there: a group name DREAM cannot
  encode is a group name `join/3` could never have registered.
- **Differential oracle**: committed at `tests/oracles/pg_oracle.toml` (13
  entries) and asserted entry-by-entry by `tests/oracle.rs` against the live
  pg host, per ADR 0008; `cargo xtask gen-pg-oracle` separately spot-checks the
  entries against a live single-node pg scope on the pinned OTP. OTP's `pg` is a
  local-ETS module, so one node fully exercises the BIF surface and its divergent
  error shapes (non-atom Scope: `[]` for the members BIFs, `function_clause` for
  `which_groups`; unknown scope on the client path: `badarg`). The `erly-pg-tokio`
  oracle separately covers the client RPC wire behaviour against a real OTP peer.
- **v0.5 oracle coverage and correctness pass: two former DREAM-vs-OTP divergences FIXED.** The
  oracle pins the `join/3` argument-validation error reasons, the `leave/3`
  `ok | not_joined` shape, and the `demonitor/2` always-`ok` shape (live against
  OTP 29.0.5). Two genuine divergences surfaced during oracle coverage and were
  fixed in a correctness pass; the
  `host_bif_dispatch.rs` reason-checking tests are now active guards (no longer
  `#[ignore]`d):
  - `join(Scope, Group, NonPidNonList)` (e.g. an atom): now
    `error:function_clause`: `extract_pids` reports `PidOrPidsGuardMiss` for a
    bare non-pid/non-list arg (the join/3 head guard `when is_pid; is_list`
    misses, `pg.erl` join/3 line 236).
  - `join(Scope, Group, NonLocalPid)` (or a list with a non-pid): now
    `error:{nolocal, Bad}`: a non-local pid threads through the typed
    `HostRuntimeError::PidNotLocal { pid }` (the task identifies the first
    non-local pid via the node identity), a non-pid list element through
    `PgBifError::NotLocal(elem)` (`ensure_local/1`, `pg.erl` lines 657-668). The
    string-match on `.contains("local")` the earlier review flagged is gone.
  - `demonitor/2` always returns `ok` in OTP 29.0.5: `data_publisher:
    unsubscribe/2` is idempotent and `flush/1` always returns `ok` (`pg.erl`
    lines 350-352, 672-678). The OTP-28 `ok | false` shape no longer applies.
- **Deferred (deliberate scope boundary):** the dist-acceptor-wire oracle and any
  cross-node hot-reload oracle are not in the current oracle: they defer to a follow-on
  mini-pass once the TLS dist and canary/rollback work land, since their wire/
  coordinator surface is in flight on the same workspace and not yet
  merged-and-stable. This is a scope boundary, not an omission.

## Out of scope

### Out of domain

- Distribution wire protocol. Lives in `dreamvm-distribution`.
- Process lifecycle. Lives in `dreamvm-process`.
- Atom table. Lives in `dreamvm-atom-table`.

### Deferred (with engineering reason)

- ~~**`pg:monitor_scope/1` and `pg:monitor/2` caller-pid sentinel.**~~
  CLOSED: the real caller pid is now threaded through both dispatch shapes.
  The host task maintains the
  provenance-preserving `Ref -> (caller_pid, scope)` map and accepts an ordered
  `SubscriberDown` command through `cleanup_dead_subscriber(pid)`. Keeping the
  map with the host makes cleanup correct even when the caller exits after its
  monitor was admitted but before its reply future was polled. The selected
  scheduler's exact owner-exit terminal invokes the same subscriber cleanup.
  This mirrors OTP
  `data_publisher`'s `{'DOWN', subscribe}` -> `remove_subscribe` path
  (`data_publisher.erl` line 261). Direct cleanup, isolation, idempotence, and
  dropped-completion ordering retain focused regressions.

- ~~**Member auto-removal on death.**~~ CLOSED: OTP's scope `gen_server`
  monitors every *member*
  pid and removes it from all its groups on the member's `{'DOWN', ...}`
  (`pg.erl::handle_info({'DOWN', ...})`). Each scope now takes that monitor
  from its own resident pid through `DreamSubstrateTx`, so the scheduler's
  `{'DOWN', ...}` is delivered to the scope's mailbox and reaches the registry
  on its own. `PgHostHandle::member_down(pid)`
  -> `HostCommand::MemberDown` remains as the explicit entry point for a caller
  that observed the exit itself; it reaps the pid from every group in every scope
  (one `PgHost::leave` per occurrence, so the per-occurrence `leave`
  notifications and the merged-overlay broadcast match OTP exactly (verified
  against OTP 29.0.5: a pid joined N times fires N `leave` notifications on
  death)). Covered by `dreamvm-host-runtime`'s `dead_member_*` and
  `duplicate_join_is_observed_with_multiplicity` tests. The selected
  scheduler's exact owner-exit terminal now drives `member_down` after
  subscriber cleanup.

## Dependencies

- `dreamvm-term` (workspace, layer 4). `Term`, `Repr`, `AtomIndex`.
- `dreamvm-error` (workspace, layer 5). `Exception`.
- `dreamvm-atom-table` (workspace, layer 5). `AtomTable` for atom interning.
- `dreamvm-resources` (workspace, layer 5). Shared native trap completion.
- `dreamvm-etf` (workspace, layer 5). Canonical DREAM<->ETF term conversion
  for group names.
- `dreamvm-host-runtime` (workspace, layer 8). `PgHostHandle`: the supervised
  host-side pg scope server backing the v0.5 host BIFs.
- `erly-symbols` (workspace). `Atom`, `Pid` identity types.
- `erly-etf` (workspace). `Term` (wire-level ETF term).
- `erly-pg-tokio` (workspace). `PgClient` async query surface.
- `erly-erldist-tokio` (workspace). `DistConnection` type for `PgScope`.
- `thiserror` (workspace). `PgBifError` derive.
- `tokio` (workspace). Async client synchronization and test runtime support.
- Dev: `dreamvm-test-harness`, `serde`, `toml` (oracle loading);
  `erly-otp-harness` (mock adapter); `num-bigint` (reference bigint for the
  group-name digit-shape test).

## OTP citations

- `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
- `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
- `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.
- `-type group() :: term().`: `lib/kernel/src/pg.erl` line 167. Neither
  `join/3` nor the read BIFs guard the group argument, so every term is a legal
  group name. Verified on the pinned OTP 29.0.5: `pg:join(s, fun() -> ok end,
  self())` followed by `pg:get_members(s, F)` returns the member, and
  `pg:which_groups(s)` lists the fun.
- `pg:join/3` local-only semantics (`ensure_local` + `data_publisher:update`):
  `lib/kernel/src/pg.erl` lines 235-238 and 657-668.
- `pg:which_groups/1` unknown-scope asymmetry (no `try`/`catch` around
  `ets:match`): `lib/kernel/src/pg.erl` lines 412-413.

## Performance budget

- Workload: a pg BIF call is a thin term-conversion shim plus a single
  round-trip to the local host task (host surface) or one async RPC to a peer
  (client surface). Membership reads (`get_members`/`which_groups`) are the hot
  path under Phoenix.PubSub fan-out.
- Budget: per-call cost is dominated by the host/peer round-trip, not by this
  crate's term conversion (one allocation per pid/group in the result list).
  No DREAM-side caching layer; the host's ETS overlay owns the membership index.
  This crate adds no algorithmic complexity beyond O(result size) conversion.
- Benchmarks: none crate-local yet. The cluster-level pg-mesh throughput is
  exercised by `dreamvm-acceptance` (`just acceptance`, Phoenix.PubSub +
  Presence convergence); a dedicated criterion bench is deferred until a
  realistic-N pg fan-out workload is identified as a measured bottleneck.

## Runtime stance

Async-permitted. Both the client and host dispatch surfaces return
`NativeOutcome::Trap(future)` for wait-bearing work, so only the calling
process parks (resilience.md, ADR 0012 amendment). `PgHostHandle` admits each
command synchronously, then returns a future for the reply; it neither owns nor
drives a runtime. Foundation-tier async-free rules do not apply: this is a
layer-8 BIF adapter crate.

## Definition of done

### v0.4 client-side (complete)

- [x] `pg:which_groups/1`, `pg:get_members/2`, `pg:get_local_members/2`
      implemented via `PgBifDispatch` (client RPC, `BifReturn::Trap`).
- [x] Term-conversion + arg-extraction + error-mapping integration tests
      (`tests/bif_dispatch.rs`).
- [x] Scope confirmation: client-only is correct for v0.4; join/leave/monitor
      deferred to v0.5 with principled engineering reasons documented above.

### v0.5 host-side (complete)

- [x] `pg:join/3`, `leave/3`, `monitor_scope/1`, `monitor/2`, `demonitor/2`
      and the host-backed read BIFs implemented via `PgHostBifDispatch` against
      a real supervised `PgHostHandle` (`tests/host_bif_dispatch.rs`).
- [x] Group-key encode/decode symmetric across atom, binary, integer, float,
      bigint, ref, port, map, list, tuple (`term_conv`).
- [x] Committed oracle `tests/oracles/pg_oracle.toml` loaded and asserted
      entry-by-entry by `tests/oracle.rs` (ADR 0008).
- [x] Scope doc at `Status: ready`.
- [x] All five preflight gates green (fmt, clippy, check-layers, test, build).

## Verification

The pg host is a real supervised task, and the committed oracle is asserted
against a live pg scope, so the useful focused commands are:

```bash
cargo test -p dreamvm-bif-pg --test bif_dispatch
cargo test -p dreamvm-bif-pg --test host_bif_dispatch
cargo test -p dreamvm-bif-pg --test oracle
cargo test -p dreamvm-bif-pg --lib
cargo test -p dreamvm-bif-pg --doc
```

`cargo xtask gen-pg-oracle` spot-checks the committed oracle against a live
single-node pg scope on the pinned OTP; it needs the `mise install` toolchain
and is not part of `just gate`.
