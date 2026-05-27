# dreamvm-bif-pg

Status: in progress
Milestone: v0.4 (C3)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

Provides the BIF surface for OTP's `:pg` (process groups) module,
consuming `erly-pg-tokio` for the pg protocol. At v0.4 the scope is
client-side membership only: DREAM joins and leaves pg groups hosted
on a C BEAM peer.

pg host-side (DREAM hosting groups for visible-node membership) defers
to v0.5 alongside the `ThroughputPolicy` and full visible-node
distribution per plan.md.

## Scope (v0.4 deliverable)

Per plan.md C3: `dreamvm-bif-pg` -- client-side pg membership
consuming `erly-pg-tokio`. pg-host defers to v0.5.

The open question from plan.md: confirm during C3 buildout that
client-only-against-C-BEAM-host is the correct v0.4 scope.

### v0.4 deliverable

BIF list:
- `pg:start_link/0,1` -- start a pg scope.
- `pg:join/2,3` -- join a pg group.
- `pg:leave/2,3` -- leave a pg group.
- `pg:get_members/2,3` -- list members of a group.
- `pg:get_local_members/2,3` -- list local members.

This surface covers Phoenix.PubSub's pg-based broadcast mechanism.

### Deferred from v0.4 scope

- **pg host-side.** DREAM hosting pg groups for visible-node
  membership defers to v0.5 per the roadmap. The v0.4 acceptance
  criterion is client-only against a C BEAM pg host.

## Out of scope

### Out of domain

- Distribution wire protocol. Lives in `dreamvm-distribution`.
- Process lifecycle. Lives in `dreamvm-process`.

## Test strategy

- Integration test: DREAM process joins a pg group; a second process
  joins; `get_members` returns both. Verifies the join/leave/query
  lifecycle without a real C BEAM peer.
- Differential oracle: deferred to Z1; requires a live OTP node for
  cross-node membership verification.

## Runtime stance

Async. pg membership events arrive via the distribution channel.
The BIF surface is sans-io but the backing membership protocol is async.

## Dependencies (planned for C3)

- `dreamvm-term` (workspace dep). `Term`, `Repr`.
- `dreamvm-error` (workspace dep). `Exception`.
- `dreamvm-bif-traits` (workspace dep). `#[bif]` macro surface.
- `dreamvm-bif-macro` (workspace dep). `#[bif]` attribute.
- `erly-pg-tokio` (workspace dep). pg protocol host.
- `dreamvm-distribution` (workspace path dep). Distribution layer.

## Definition of done (v0.4 C3)

- `pg:*` BIF list implemented via `#[bif]`.
- Integration tests exercising join/leave/get_members lifecycle.
- Scope confirmation: client-only-against-C-BEAM-host is the
  correct v0.4 scope (documented here after C3 decision).
- Scope doc at `Status: ready`.
- All five preflight gates green.

## Open questions

- **pg host-side scope.** Confirm at C3 buildout that
  client-only-against-C-BEAM-host is correct for v0.4. If the
  acceptance criterion for v0.4 requires DREAM to host pg groups
  (not just join C BEAM-hosted groups), this crate moves to layer 9
  and the scope expands.
- **`erly-pg-tokio` existence.** Verify the crate exists in
  `~/projects/erly/crates/` before C3 starts. If missing, follow the
  "Working on erly directly" pattern.
