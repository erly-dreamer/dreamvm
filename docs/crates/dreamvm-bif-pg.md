# dreamvm-bif-pg

Status: ready
Milestone: v0.4 (C3); v0.5 (C7: host-side pg BIFs + cross-node wiring);
  post-v0.4 audit (non-atom Scope error shapes, group() ETF term shape,
  gen-pg-oracle live against OTP 29.0.1)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface for OTP's `:pg` (process groups) module,
consuming `erly-pg-tokio` for the pg query protocol. At v0.4 the scope is
client-side, read-only: DREAM queries pg groups hosted on a C BEAM peer.

## Scope confirmation (C3 buildout)

**Client-only against a C BEAM pg host is the correct v0.4 scope.**

The read-only BIFs (`which_groups`, `get_members`, `get_local_members`) map
directly to `erly-pg-tokio`'s `PgClient` RPC surface.

`pg:join`, `pg:leave`, `pg:monitor`, `pg:demonitor` **require a local pg
scope process** on the DREAM node. OTP's `pg:join/3` calls
`ensure_local(PidOrPids)` (which rejects non-local pids with
`error:{nolocal, Pid}`) and
then dispatches to `data_publisher:update/2` on the local scope server
(`pg.erl` lines 236-238). This is a local operation -- NOT an RPC to the
remote host. DREAM cannot implement these without hosting a local pg scope
process, which is the v0.5 host-side scope work. The deferral is principled,
not a "we'll get to it later" deferral.

## Scope (v0.4 deliverable -- shipped at C3)

### BIFs shipped

- `pg:which_groups/1` -- list non-empty groups in a scope (RPC to C BEAM).
- `pg:get_members/2` -- list all pids in a group across the cluster (RPC).
- `pg:get_local_members/2` -- list pids on the peer node in a group (RPC).

These cover Phoenix.PubSub's pg-based broadcast membership query surface.

### Architecture

- `PgScope` -- wraps `PgClient<DistConnection>` via `Arc<tokio::sync::Mutex>`
  with a `Handle`. Exposes async query methods. `block_on` bridges from the
  sync BIF dispatch layer to the async pg client.
- `PgBifDispatch` -- stateful dispatch table holding `Arc<PgScope>` and
  `Arc<AtomTable>`. Exposes `lookup(module, fn, arity) -> Option<PgBifId>`
  and `dispatch(id, args) -> Result<Term, Exception>`.
- `term_conv` -- minimal DREAM<->ETF converter for pg BIF arguments and
  results. Covers atoms, integers, binaries, tuples, lists, pids.
- `error` -- `PgBifError` type; Scope/group shape errors map to `badarg`,
  `join/3` / `leave/3` PidOrPids guard misses to `function_clause`, non-local
  pids / non-pid list elements to `error:{nolocal, Bad}`, client errors to
  `error:{pg_error, Msg}`.

### Design note: why not `BIF_REGISTRY` / `BifFn` (ADR 0003 permanent exemption)

The `BifFn` function-pointer pattern (from `dreamvm-error`) used by
`dreamvm-bif-erlang`, `dreamvm-bif-crypto`, and `dreamvm-bif-lists` is for
**stateless** BIFs. The pg BIFs are backed by live async infrastructure
(`PgScope` holds a `PgClient`; `PgHostBifDispatch` holds a `PgHostHandle`).
`PgBifDispatch` / `PgHostBifDispatch` are struct-based dispatch tables that
carry that state. Stateless BIFs use `BifFn` pointers; stateful / network BIFs
use struct-dispatch.

This exemption from ADR 0003 is **permanent** (ADR 0003 amendment, commit
`c4d9d4e`, 2026-06-04). Forcing pg into the free-function shim model would
require pushing the live infrastructure into a thread-local or global --
the inverse of the scheduler-on-its-own-thread direction. The 5 hand-rolled BIF
crates that completed the `#[bif]` migration (asn1, crypto, file, ssl, inet) all
use the free-function model; pg is the single principled holdout. See
`docs/decisions/0003-bif-macro-discipline.md`.

### Test approach: Option B (mock adapter, smoke deferred)

Tests use `MockAsyncAdapter` from `erly-otp-harness` to drive `PgClient`
through the BIF term-conversion wiring without a live C BEAM peer. 21
tests cover:
- `extract_scope_atom` arg extraction
- `dream_to_etf_group` DREAM -> ETF conversion (happy paths + unsupported shapes)
- `etf_pids_to_dream_list` pid-list result conversion
- `etf_groups_to_dream_list` group-name list conversion
- `PgClient` async round-trip through mock adapter (which_groups, get_members,
  get_local_members)
- `PgBifError` -> `Exception` mapping

Real integration (Option A: live C BEAM peer) defers to Z2. Engineering
reason: the `erly-pg-tokio` client is already tested against the real OTP
wire in its own integration tests; `dreamvm-bif-pg`'s responsibility is
the DREAM term-conversion and dispatch wiring.

## Host-side pg BIFs (v0.5 C7 -- shipped)

The v0.4 deferral of the mutating BIFs is **lifted at C7**: DREAM now hosts a
local pg scope process (`dreamvm-host-runtime`'s supervised
`erly-pg-host-tokio` task, C6), so the local operations OTP's `pg` keeps
node-local are implementable. The host-side surface lives in
`host_dispatch::PgHostBifDispatch`, backed by a `PgHostHandle` + the atom table
(kept separate from the client `PgBifDispatch<A>` so the v0.4 client surface
stays untouched and no adapter generic threads through the host path).

### BIFs shipped at C7

- `pg:join/3` (Scope, Group, Pid | [Pid]) -- add local pid(s) via a single
  atomic `PgHost::join_many`. A non-pid/non-list arg misses the join/3 head
  guard -> `error:function_clause`; the FIRST element (in list order) that is
  non-pid OR non-local -> `error:{nolocal, Bad}`, matching OTP `ensure_local/1`'s
  `lists:foreach` first-failure reporting. H1 fixed these reasons (they were
  `badarg`). The BIF validates locality itself, in list order, against the node
  name held in `PgHostBifDispatch` (so the `Bad` element matches OTP even when a
  non-local pid precedes a non-pid); the host's `ensure_local` is a redundant
  defense whose typed `HostRuntimeError::PidNotLocal { pid }` still maps to
  `{nolocal, Pid}`.
- `pg:leave/3` -- remove local pid(s) via a single atomic `PgHost::leave_many`;
  returns `ok` or `not_joined` (OTP list-path semantics: `not_joined` only when
  NONE of the pids were members). Same `function_clause` / `{nolocal, Bad}`
  argument-validation classes as `join/3`.
- `pg:monitor_scope/1` -- subscribe to every group; returns `{Ref, #{Group =>
  [Pid]}}`.
- `pg:monitor/2` -- subscribe to one group; returns `{Ref, [Pid]}`.
- `pg:demonitor/2` -- cancel a subscription; returns `ok | false`.
- `pg:get_members/2` / `get_local_members/2` / `which_groups/1` (host-backed)
  -- return the **merged overlay** (local + every connected peer's
  contribution), which is what OTP's `get_members` reflects.

### Cross-node wiring (C7)

The pg scope is a registered process; cross-node sync rides over DREAM's
distribution as a REG_SEND to the scope name on the peer (NOT the host's own
Mode-A erly node, which has no transport):

- **Scope registration + `enable_peer_broadcast`:** at host start, C7's wiring
  registers the scope name -> the `SupervisedPgHost` process pid in the
  `ProcessTable` and calls `PgHostHandle::enable_peer_broadcast`.
- **Inbound:** an inbound REG_SEND to the scope name is resolved by
  `dreamvm_distribution::router` to the host process and delivered to its
  mailbox; `SupervisedPgHost::handle_message` converts the DREAM term to ETF
  and feeds it into `PgHost::handle_peer_message` (the discover / local_data /
  update state machine). Proven end to end in
  `dreamvm-node/tests/pg_host_wiring.rs`.
- **Outbound (directed):** `DreamNode::send_pg_protocol` (single-peer) and
  `broadcast` (fan-out) flush a REG_SEND to the scope name on a peer -- the leg
  the host's protocol messages ride. The outbound test in `pg_host_wiring.rs`
  proves a REG_SEND to the scope name reaches a real erly peer over the wire.
- **Outbound (self-initiated) -- convergence closed (ERLY-4):** the host's own
  `discover` / `local_data` / `update` sends are produced inside its Mode-A
  erly node (no peer transport). They are captured via the erly
  `Node::enable_outbound_capture` seam, surfaced to the coordinator as
  `PgOutbound`s (`dreamvm-host-runtime`'s `PgOutboundEvents`), and re-emitted by
  `DreamNode` as REG_SENDs to the scope name on the peer in its drive paths
  (`connect` / `accept*` / `poll_all`). This is the leg C7 left dropping
  silently; it now closes the loop.
- **Peer lifecycle:** `DreamNode` (L9) owns an optional `PgHostHandle` and
  drives `peer_connected` on dial/accept and `peer_disconnected` on nodedown
  (the C4 seam), downward L9 -> L8.

### Two-live-DREAM-node convergence (closed, ERLY-4)

The full cross-node round-trip -- a pid joined to a group on node A appears in
node B's `get_members` over the wire, and vice versa -- is proven by the
load-bearing two-node test `dreamvm-node/tests/pg_cross_node_convergence.rs`
(real private EPMD, real dist, two real `DreamNode`s each hosting a real
`erly-pg-host-tokio` `PgHost`, no mocking). It covers both convergence paths:
join-then-connect (the host's `local_data` snapshot reply to a peer's discover)
and connect-then-join (the incremental `update` delta broadcast). The 3-node
acceptance harness (Phoenix.PubSub + Presence) builds on this closed loop.

### Notes

- **Differential oracle**: committed at `tests/oracles/pg_oracle.toml`,
  spot-checked by `cargo xtask gen-pg-oracle` against a live single-node pg
  scope on the pinned OTP. OTP's `pg` is a local-ETS module, so one node fully
  exercises the read-only BIF surface (`get_members`, `get_local_members`,
  `which_groups`) and the divergent error shapes (non-atom Scope: `[]` for the
  members BIFs, `function_clause` for `which_groups`; unknown scope: `badarg`).
  The `erly-pg-tokio` oracle separately covers the client RPC wire behaviour
  against a real OTP peer. The earlier deferral to a multi-node "Z2" round-trip
  was unnecessary: nothing in the read-only surface requires a cluster.
- **v0.5 Z3 coverage + H1: two former DREAM-vs-OTP divergences FIXED.** The
  oracle gained the `join/3` argument-validation error reasons and a
  `demonitor/2` non-divergence entry (`gen-pg-oracle` spot-checks 8-10, live
  against OTP 28.3 / 29.0.1). Two genuine divergences surfaced at Z3 and were fixed in H1;
  the `host_bif_dispatch.rs` reason-checking tests are now active guards (no
  longer `#[ignore]`d):
  - `join(Scope, Group, NonPidNonList)` (e.g. an atom): now
    `error:function_clause` -- `extract_pids` reports `PidOrPidsGuardMiss` for a
    bare non-pid/non-list arg (the join/3 head guard `when is_pid; is_list`
    misses, kernel-10.5 `pg.erl` join/3).
  - `join(Scope, Group, NonLocalPid)` (or a list with a non-pid): now
    `error:{nolocal, Bad}` -- a non-local pid threads through the typed
    `HostRuntimeError::PidNotLocal { pid }` (the task identifies the first
    non-local pid via the node identity), a non-pid list element through
    `PgBifError::NotLocal(elem)` (`ensure_local/1`, kernel-10.5 `pg.erl`). The
    string-match on `.contains("local")` the Z3 review flagged is gone.
  - `demonitor/2` on the simple cancel-then-unknown path matches OTP (`ok` then
    `false`); the `flush/1`-tied return only differs with queued update
    messages, which the read-only path has none of (deferred refinement, plan
    open question). Recorded so a future change cannot silently regress it.
- **Deferred (deliberate Z3 boundary):** the dist-acceptor-wire oracle and any
  cross-node hot-reload oracle are NOT in Z3 -- they defer to a follow-on
  mini-pass once C5 (TLS dist) and D3 (canary/rollback) land, since their wire/
  coordinator surface is in flight on the same workspace and not yet
  merged-and-stable. This is a scope boundary, not an omission.

## Out of scope

### Out of domain

- Distribution wire protocol. Lives in `dreamvm-distribution`.
- Process lifecycle. Lives in `dreamvm-process`.
- Atom table. Lives in `dreamvm-atom-table`.

### Deferred (with engineering reason)

- ~~**`pg:monitor_scope/1` and `pg:monitor/2` caller-pid sentinel.**~~
  CLOSED: the real caller pid is now threaded through `dispatch(id, args,
  caller_pid: &ErlPid)`. `PgHostBifDispatch` maintains a `subscriber_map`
  (Ref -> caller_pid) and exposes `cleanup_dead_subscriber(pid)` which
  sweeps all refs for the dead pid and calls the host's `demonitor`. This
  mirrors OTP `data_publisher`'s `{'DOWN', subscribe}` -> `remove_subscribe`
  path (`data_publisher.erl` line 261). The interpreter wiring (Signal::Down
  -> cleanup_dead_subscriber) is deferred until the PgHostBifDispatch context
  slot lands in the scheduler; the mechanism itself is complete and covered
  by 4 new tests (`cleanup_dead_subscriber_removes_*`, `_is_idempotent`,
  `_does_not_touch_other_subscribers`).

## Dependencies (v0.4 C3)

- `dreamvm-term` (workspace, layer 4). `Term`, `Repr`, `AtomIndex`.
- `dreamvm-error` (workspace, layer 5). `Exception`.
- `dreamvm-atom-table` (workspace, layer 5). `AtomTable` for atom interning.
- `dreamvm-distribution` (workspace, layer 8). Term conversion helpers.
- `erly-symbols` (workspace). `Atom`, `Pid` identity types.
- `erly-etf` (workspace). `Term` (wire-level ETF term).
- `erly-pg-tokio` (workspace). `PgClient` async query surface.
- `erly-erldist-tokio` (workspace). `DistConnection` type for `PgScope`.
- `num-bigint` (workspace). BigInt conversion in group arg encoding.
- `thiserror` (workspace). `PgBifError` derive.
- `tokio` (workspace). `Handle`, `Mutex` for async bridge.

## OTP citations

- `pg:which_groups/1`: `lib/kernel/src/pg.erl` lines 406-413.
- `pg:get_members/2`: `lib/kernel/src/pg.erl` lines 357-375.
- `pg:get_local_members/2`: `lib/kernel/src/pg.erl` lines 380-398.
- `pg:join/3` local-only semantics (`ensure_local` + `data_publisher:update`):
  `lib/kernel/src/pg.erl` lines 235-238 and 657-668.
- `pg:which_groups/1` unknown-scope asymmetry (no `try`/`catch` around
  `ets:match`): `lib/kernel/src/pg.erl` lines 412-413.

## Definition of done (v0.4 C3 -- complete)

- [x] `pg:which_groups/1`, `pg:get_members/2`, `pg:get_local_members/2`
      implemented via `PgBifDispatch`.
- [x] 21 integration tests covering term conversion, arg extraction, async
      round-trip, and error mapping.
- [x] Scope confirmation: client-only is correct; join/leave/monitor defer
      to v0.5 with principled engineering reasons documented above.
- [x] Scope doc at `Status: ready`.
- [x] All five preflight gates green (fmt, clippy, check-layers, test, build).
