# dreamvm-bif-pg

Status: ready
Milestone: v0.4 (C3); post-v0.4 audit (non-atom Scope error shapes, group() ETF term shape,
  gen-pg-oracle live against OTP 28.3)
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
`ensure_local(PidOrPids)` (which rejects non-local pids with `badarg`) and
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
- `error` -- `PgBifError` type; arg-shape errors map to `badarg`, client
  errors map to `error:{pg_error, Msg}`.

### Design note: why not `BIF_REGISTRY` / `BifFn`

The `BifFn = fn(&[Term]) -> Result<Term, Exception>` function-pointer
pattern used by `dreamvm-bif-erlang`, `dreamvm-bif-crypto`, and
`dreamvm-bif-lists` is for **stateless** BIFs. The pg BIFs are backed by a
live network connection and require state (`PgScope` holds the
`PgClient`). `PgBifDispatch` is a struct-based dispatch table that holds
the connection state. Stateless BIFs use `BifFn` pointers; stateful /
network BIFs use struct-dispatch.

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

## Deferred from v0.4 scope

- **`pg:join/3`, `pg:leave/3`**: require local pg scope process
  (`data_publisher` server on the DREAM node). OTP's `pg:join/3` calls
  `ensure_local(PidOrPids)` -- local pids only -- and dispatches to
  `data_publisher:update/2` (`pg.erl` lines 236-238). Cannot be done
  without v0.5 host-side pg. Engineering reason: local operation, not RPC.
- **`pg:monitor_scope/1`, `pg:monitor/2`, `pg:demonitor/2`**: require local
  `data_publisher` subscription. The `{Ref, join|leave, Group, Pids}`
  notifications arrive via the local process mailbox -- no remote mechanism.
  Engineering reason: same local scope dependency.
- **pg host-side**: DREAM hosting pg groups for visible-node membership.
  Defers to v0.5 alongside the `ThroughputPolicy` and full visible-node
  distribution. Engineering reason: requires dist acceptor + EPMD
  registration, not yet in scope.
- **Differential oracle**: committed at `tests/oracles/pg_oracle.toml`,
  spot-checked by `cargo xtask gen-pg-oracle` against a live single-node pg
  scope on the pinned OTP. OTP's `pg` is a local-ETS module, so one node fully
  exercises the read-only BIF surface (`get_members`, `get_local_members`,
  `which_groups`) and the divergent error shapes (non-atom Scope: `[]` for the
  members BIFs, `function_clause` for `which_groups`; unknown scope: `badarg`).
  The `erly-pg-tokio` oracle separately covers the client RPC wire behaviour
  against a real OTP peer. The earlier deferral to a multi-node "Z2" round-trip
  was unnecessary: nothing in the read-only surface requires a cluster.

## Out of scope

### Out of domain

- Distribution wire protocol. Lives in `dreamvm-distribution`.
- Process lifecycle. Lives in `dreamvm-process`.
- Atom table. Lives in `dreamvm-atom-table`.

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
