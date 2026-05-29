# dreamvm-host-runtime

Status: in progress
Milestone: v0.5 (C6)
Layer: 8 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The adapter that runs `erly-pg-host-tokio`'s host-side pg scope server as a
tokio task supervised by a DREAM Rust process. This is "pg integration Option
A" from the v0.5 plan: rather than teaching the interpreter to host a pg scope
in pure BEAM, DREAM owns a real tokio task (the pg host) and supervises it
through a `dreamvm-rust-process` so its lifecycle is tied to a DREAM process
(restart, link, monitor, shutdown) exactly like any other supervised child.

`dreamvm-bif-pg` (layer 8) consumes this crate: at v0.4 the pg BIFs are
client-only (read-only RPC to a remote C BEAM pg host); v0.5 makes DREAM a real
pg host, and the host-side scope server plus its cross-node peer-broadcast wiring
(chunk C7, built on the ERLY-1 peer-broadcast work in `erly-pg-host-tokio`) live
behind this adapter. The host runtime is the seam between the async erly host
task and DREAM's synchronous process/scheduler world.

### Layer decision (8) and reasoning

The layer is constrained from both directions:

- **Lower bound (its dependencies):** it depends on `dreamvm-rust-process` and
  `dreamvm-sched` (both layer 7) to own and supervise the host task, plus
  `erly-pg-host-tokio` (an erly crate, below the DREAM graph). Dependencies are
  downward, so this crate must sit at layer >= 7.
- **Upper bound (its consumer):** `dreamvm-bif-pg` is at layer 8 and consumes
  this crate. A consumer cannot depend upward, so this crate must sit at layer
  <= 8.

That bounds it to layer 7 or layer 8. Layer 8 is the correct choice and is
**not ambiguous**: it places `dreamvm-host-runtime` alongside the other
distribution-tier crates (`dreamvm-distribution`, `dreamvm-jit-cranelift`,
`dreamvm-bif-pg` are all layer 8), depends cleanly downward on the layer-7
process/scheduler crates, and lets `dreamvm-bif-pg` (8) consume it as a
same-layer dependency (the same-layer DAG is allowed per the erly-equivalent
rule, ADR 0001). Layer 9 is explicitly wrong: `dreamvm-bif-pg` (8) would then
have to depend upward on a layer-9 crate, a layer violation. Layer 7 would also
satisfy the bounds, but layer 8 keeps it grouped with the cross-node/
distribution adapter tier it belongs to conceptually, and reserves layer 7 for
the core runtime + process/scheduler crates rather than network-host adapters.

So: **layer 8, unambiguous.** (The plan's "8/9" note reflected pre-analysis
uncertainty; the consumer at 8 forecloses 9.)

Option B (a generic `erly-host-trait`-based adapter) is revisited only if
`erly-host-trait` lands; until then Option A (concrete `erly-pg-host-tokio`
wrapper) is the shape.

## Scope

- Spawn `erly-pg-host-tokio`'s host scope server as a tokio task on DREAM's
  runtime.
- Supervise that task via a `dreamvm-rust-process`: the host task's lifecycle
  (start, link/monitor, shutdown, restart-on-crash) is owned by a DREAM process
  so it participates in DREAM supervision semantics.
- Bridge between the async host task and the synchronous BIF/scheduler world
  (the `block_on` / channel seam, mirroring `dreamvm-bif-pg`'s `PgScope`
  bridge but on the host side).
- Provide the handle that `dreamvm-bif-pg` (C7) uses to wire the host-side pg
  scope server, local pg BIFs (`join/3`, `leave/3`, `monitor_scope/1`,
  `monitor/2`, `demonitor/2`), and the cross-node peer-broadcast fan-out
  (consuming ERLY-1's sync protocol in `erly-pg-host-tokio`).
- Lifecycle integration with `dreamvm-node`'s peer pool (C3) and nodedown
  fan-out (C4) so peer connect/disconnect drives the host's remote-view sync.

## Out of scope

### Out of domain

- **The pg wire protocol and sync state machine.** Lives in `erly-pg` (codec)
  and `erly-pg-host-tokio` (host membership + the ERLY-1 cross-node sync). This
  crate adapts and supervises that host; it does not implement pg semantics.
- **The pg BIF surface.** `dreamvm-bif-pg` owns `join`/`leave`/`monitor`/
  `which_groups`/`get_members`; this crate provides the host handle those BIFs
  drive (C7).
- **Distribution transport / EPMD / handshake.** `dreamvm-distribution` and
  `dreamvm-node` own the peer connections; this crate consumes the peer
  connect/disconnect events.

### Deferred (with engineering reason)

- **Generic host-trait adapter (Option B).** Engineering reason: a generic
  `erly-host-trait`-based adapter only earns its abstraction once a second host
  consumer exists; with pg as the sole host this milestone, a generic trait
  would be a single-user abstraction (a "costume" per simplicity.md). Revisit
  when a second `erly-*-host-tokio` needs the same supervision wrapper.
- **Host-task overload protection / backpressure tuning.** Engineering reason:
  the acceptance workload (counter + PubSub + Presence, DB-free) does not push
  the pg host into overload; a backpressure policy with no load to validate it
  against would be untested. Folds into the v0.6 cluster-ops hardening pass.

## Dependencies (v0.5)

- `dreamvm-term` (workspace, layer 4) -- `Term` for the bridge surface.
- `dreamvm-error` (workspace, layer 5) -- `Exception`.
- `dreamvm-rust-process` (workspace, layer 7) -- the supervising DREAM process.
- `dreamvm-sched` (workspace, layer 7) -- scheduler integration for the bridge.
- `erly-pg-host-tokio` (workspace) -- the host scope server being adapted.
- `tokio` (workspace) -- runtime/handle for the host task.

## Definition of done

- [ ] `erly-pg-host-tokio` host scope server runs as a supervised tokio task.
- [ ] Host-task lifecycle owned by a `dreamvm-rust-process` (start/link/monitor/
      shutdown/restart).
- [ ] Async-host <-> sync-BIF bridge implemented.
- [ ] Handle surface consumed by `dreamvm-bif-pg` C7 (host scope + local BIFs +
      peer-broadcast).
- [ ] Peer connect/disconnect (C3/C4) drives remote-view sync.
- [ ] Depends on ERLY-1 (peer-broadcast in `erly-pg-host-tokio`) and C3
      (multi-peer pool); sequence after both.
- [ ] All workspace gates green (fmt, clippy, build, test, check-layers).
- [ ] Scope doc flipped to `Status: ready` with the ADR-0005 release-readiness
      walk clean.

## Open questions

- Whether the supervising process should be a single host process or one per
  pg scope. Lean: one host process owning the scope task; multi-scope is a
  Phoenix.PubSub-shards concern with no acceptance driver. Confirm during C6.
