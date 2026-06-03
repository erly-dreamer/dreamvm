# DREAM plan

The rolling plan: *Now* plus the immediately-next item, the
critical-path map to v0.5, and the forward-looking framing around them.
Past items are pruned; the doc is forward-looking and stays small
because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives
in each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope*
section. This doc carries neither; it names the current work-unit,
maps the path to the tag, and points at the others.

Target: <=270 lines. A growing backlog is `backlog.md`'s problem, not a
reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next item.
  Not a running history of the phase. Once a chunk reaches DoD, its
  narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten on each
  chunk completion -- not appended to. The git log is the canonical
  history; this section is the most-recent hand-off for an agent
  picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a buildout that
  ships across buildout + review-fix + status-flip commits is one
  chunk; replace *Last completed* when the chunk lands, not after each
  commit within it.
- *Recent discoveries* gets distilled and emptied at each loop step. A
  non-empty section after a commit means the loop was not followed.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in full;
  per-crate as a one-line survey pointer whose detail lives in the
  crate's scope doc). It does NOT accumulate here. *Open questions* is
  for genuinely-undecided items only -- decided-not-done is backlog.
- The *Critical path* table is the agent's "you are here" map. Update
  the status column when a phase closes; leave the DoD column alone
  unless the milestone scope changes.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate. Running the *real* provisioned
Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise:
**booting a real Elixir/Phoenix OTP application is "the rest of being a
real BEAM node" -- a substrate program, not a test flip.** This plan
supersedes the chunk model with a **prereqs-first boot-substrate
program** (Phases 0-7), settled against the erly-prep assumptions in
ADR 0011 and `docs/stewardship/erly-boundary.md`.

## Critical path to v0.5 tag

The "you are here" map. Each phase's DoD is the gate that promotes the
next; nothing parallel until the headline tags. Doc pointers name the
canonical reference an agent reads BEFORE starting that phase.

| Phase | Status | Definition of done | Read first |
| ----- | ------ | ------------------ | ---------- |
| 0 -- Dispatch foundation | DONE | native BIF wins over auto-loaded `nif_error` stubs at every dispatch site; exhaustive `build_bif_table()`; env-gated dispatch instrumentation (task #71) | `docs/decisions/0003-bif-dispatch.md` |
| 1 -- File I/O (erly-first) | DONE | `file:consult` of a real `.app` works end-to-end; `prim_file:*` + `file:*` registered; erly-host adopted (task #70) | `docs/stewardship/erly-boundary.md` |
| 2 -- Dual-impl + BIF gap-fill | DONE | OTP `.boot` executor + dual-AC selector (ADR 0011); survey-driven BIF gap-fill batches 1-5 | `docs/decisions/0011-dual-application-controller.md` |
| 3 -- OTP kernel/stdlib boot | DONE | `application:ensure_all_started(kernel)` reports kernel `running` on the probe at `crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]` flag dropped in the same commit when it goes green) | `docs/process/loop.md` + `docs/crates/dreamvm-interp.md` for dispatch arms |
| 4 -- Elixir + `:logger` boot | DONE | `application:ensure_all_started(elixir)` returns `{ok, _}`, the Elixir `:logger` application boots, and `logger:log(info, _)` runs through the handler chain. Probe at `crates/dreamvm/tests/phase4_elixir_boot.rs` runs on the regular gate (`#[ignore]` dropped at iter 53). | iter 53 commit + `docs/crates/dreamvm-bif-erlang.md` *v0.5 Phase 4 BIF expansion* |
| 5 -- Phoenix + bandit boot | DONE | the acceptance app at `acceptance/phoenix_app/` boots; the (plain HTTP) endpoint listens on the per-node port; PubSub + Presence are registered cross-node. Iter-8 commit drops `#[ignore]` from `phase5_phoenix_boot.rs`. HTTPS deferred to 6.2 pending crypto-BIF surface. | the acceptance app source + `acceptance/phoenix_app/lib/` |
| 6.1 -- daemon endpoint bind | DONE | each daemon's `--start dream_acceptance` boot binds the Phoenix endpoint on the per-node port; `g1a_endpoint_listens_on_each_node` in `crates/dreamvm-acceptance/tests/cluster.rs` passes against three real daemons | `phase6_endpoint_bind.rs` + harness `start_cluster_with_acceptance_app` |
| 6.2 -- HTTPS endpoint bind | DONE | each daemon's endpoint binds HTTPS on a per-node port; `g1a_endpoint_listens_on_each_node` drives a TLS handshake via `tls_client::https_connect` and passes against three real daemons | `phase6_endpoint_bind_https.rs` + `dreamvm-bif-crypto::supports` + `dreamvm-bif-ssl::tls::bif_sockname_1_inner` |
| 6.3 -- G1b assertions | gate | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) flip from `#[ignore]`-d to passing (task #25) | `crates/dreamvm-acceptance/tests/cluster.rs` |
| 7 -- close-out (tag) | gate | G2 smoke personas (#26) green; Z4 perf <=1.5x C BEAM + cold start <100ms (#31, gates the tag); Z5 release-readiness walks (#32); Z6 tag cut (#33) | `docs/process/smoke-test-discipline.md` + `~/projects/dreamvm-docs/roadmap/discussion.md` for the perf bar |

The headline tags only when the real 3-node Phoenix acceptance passes
on the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **G1a + G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS. No in-process "3 logical
nodes" shortcut (mock-the-VM anti-pattern).

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash / nodedown at the dist-link level, on-demand code
loading from disk, the unified single-scheduler run-loop (reductions +
BIF trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol + the
`dreamvm_boot_driver` BEAM-side script driver), pg cross-node
convergence, and the **G1a** cluster acceptance (4 tests, all green:
formation + TLS handshake into daemon + crash-kill9-survivors-stay-up
+ plaintext-prober-vs-TLS-daemon).

## The empirical loop (Phases 3-5)

Phases 3 / 4 / 5 are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next blocker -> implement -> repeat**
loop. The instrument is the probe at
`crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]`-d so
`just preflight` stays green; run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1` to see the current surface). Single stream;
one missing primitive at a time.

When Phase 3 closes, the same probe (or a successor) drives Phase 4 by
calling `application:ensure_all_started(elixir)`; Phase 5 by booting
the acceptance app. The pattern stays; the entry point shifts.

---

## Now

**Phase 6.3 -- cross-node delivery substrate fully wired;
remaining wedge is Phoenix-layer broadcast, not pg-mesh
convergence.** The trio of substrate fixes that close the
nodeup -> pg discover round-trip:

- **Live node identity** is now stamped onto every pid at mint
  time via `Scheduler::with_node`. `bif_node_0` is a process-BIF
  reading `ProcessTable::local_node()`; `bif_node_1` reads the
  per-term node atom. `erlang:node/0` returned `nonode@nohost`
  on a fully distributed daemon -- pg.erl's
  `Node =:= node()` guard would fire on the wrong clause if it
  ever ran.
- **External-delivery contract** consolidated via
  `ProcessTable::deliver_external`. The three sites that
  delivered messages from outside the slot dispatch
  (`DistMessage::Send` / `SendSender` / `RegSend` in
  `dreamvm-distribution::router`, plus
  `DreamNode::drain_pending_nodeups`) all had the same broken
  pattern: enqueue + push to `pending_wakeups` without flipping
  the target's status. The scheduler's signal-wakeup drain only
  wakes Runnable/Exiting processes -- pg stayed parked on
  `receive` and never processed nodeup. The helper now flips
  `Waiting -> Runnable` atomically with the mailbox push, mirroring
  the in-slot `op_send` path's `ctx.wakeups` shape.

Verified end-to-end: pg's `handle_info({nodeup, Node}, _)` fires,
emits the discover send to `{Phoenix.PubSub, PeerNode}` over the
dist queue, the remote pg receives it via `RegSend`, fires
`handle_discover` which casts `{sync, ...}` and sends the
return-discover, and the Remote map converges across all 3
nodes. Trace shows 36k+ remote-pid sends from pg per test run
(versus 0 before the fix), confirming the mesh is alive.

`just acceptance` remains 8 passed / 3 ignored. The 3 cross-node
G1b tests time out on `n1 WS read frame failed`. The blocker is
**precisely localised** by the `DREAMVM_TRACE_PG_PAYLOAD` agent
investigation: pg sync casts ship the LOCAL PG2Worker pid n2 ->
n1 / n3 (6 outbound + 6 inbound observed across the 3-node mesh,
contents verified by the payload trace). The receiver `handle_
cast({sync, Peer, Groups}, _)` -> `handle_sync` -> `sync_groups`
-> `join_remote_update_ets` -> `ets:insert(Scope, {Group,
[Pid | All], Local})` is the OTP path. **The ETS insert NEVER
runs on the receive side.** Pg's local ETS table on every node
holds only the local PG2Worker, so `PG2.broadcast`'s `for pid
<- pids, node(pid) != node()` filter returns empty and no cross-
node `{:forward_to_local, ...}` send ever fires. The 36k+
remote-pid sends are the cluster's pg discover / sync / monitor
chatter, NOT broadcasts.

Three hypotheses to verify next (each is a single-chunk fix):
(a) `gen_server` cast-dispatch fails to pattern-match
`handle_cast({sync, Peer, Groups}, _)` for cross-node Pid keys;
(b) `notify_group` raises inside `join_remote_update_ets` and
the failure silently crashes the receiver scope process;
(c) the `ets:lookup` at the start of `join_remote_update_ets`
fails for some substrate reason (table type, key shape).

**Definition of done (Phase 6.3):** the 4 G1b tests flip from
`#[ignore]` to passing under `just acceptance`. 1/4 done; 3/4
gated on the pg `handle_sync` substrate gap above.

## Up next

**Isolate the pg `handle_sync` substrate gap (task #37).** Next
probe path:

1. **Trace `ets:lookup` calls** on the Phoenix.PubSub table
   paired with the existing `ets:insert` trace. If `join_remote_
   update_ets` runs, both fire; if it never runs, neither fires.
2. **Patch the on-disk `pg.beam`** (under
   `~/.local/share/mise/installs/erlang/28.3/lib/kernel-10.5/`)
   to add a `?LOG_NOTICE` at `join_remote_update_ets` entry.
   That definitively answers "is the function ever reached" --
   if no, hypothesis (a) wins; if yes, follow the body to find
   where it derails.
3. **Re-add the `DREAMVM_TRACE_PG_PAYLOAD` helper** the agent
   prototyped (was reverted at end of investigation). The
   helper trace_pg_payload(msg, kind, target_label, target_id)
   in `dreamvm-distribution::router` (and the mirror
   `trace_pg_payload_outbound` in `dreamvm-distribution::
   client`) is durable diagnostic infra worth landing.

**Cross-cutting backlog items not gated on the broadcast wedge:**

1. **g1b_rolling_reload_keeps_sessions** -- empty body + needs
   the local-code-load / cluster-prepare 2PC serialisation seam.
2. **Rust-AC sunset (ADR 0012).** Documented; the implementation
   chunk (remove `dispatch_application_controller` intercept,
   repoint `seed_sys_config` / `seed_app_env` to `ets:*` against
   OTP's `ac_tab`, simplify daemon boot) is parked behind a
   clear scope-doc but unblocked.

The trap-substrate diagnostics (`DREAMVM_TRACE_TRAPS`,
`DREAMVM_TRACE_EXCEPTIONS`, `DREAMVM_TRACE_EXIT_TO=name` (now
covers `exit/2` BIF leg too), `DREAMVM_TRACE_IOLIST_BADARG`,
`DREAMVM_TRACE_SEND`, `DREAMVM_TRACE_DIST_SEND`,
`DREAMVM_TRACE_NODEUP`, `dreamvm-tls-accept`,
`dreamvm-trap-drain ... -> DISCONNECTED`,
`dreamvm-trap-resume pid=... -> wake|drop`) + the single-daemon
no-dist variant + `cleanup_owned_ets_tables` are durable infra;
they stay on `main` to keep the next iter cheap.

## Last completed

**Phase 6.3 cross-node delivery substrate: live node identity +
external-delivery contract.** Three chunks landed this session
(all `just preflight` green; `just acceptance` 8/3 throughout):

- **Live node identity** -- `Scheduler::with_node` (new ctor;
  `Scheduler::new` keeps the `nonode@nohost` default) accepts a
  configured node name, builds the `ProcessTable` with
  `PidGenerator::new(node)`, and stamps the live atom onto every
  pid the VM mints. `erlang:node/0` moves to
  `PROCESS_BIF_REGISTRY` and reads `ProcessTable::local_node()`;
  `erlang:node/1` reads the per-term node atom (pid / port / ref).
  The daemon plumbs `config.node` through. Without this, pg's
  `Node =:= node()` guard and every `{Mod, node()}` registered-
  name shape would fire on the wrong clause on a real cluster.

- **External-delivery contract via
  `ProcessTable::deliver_external`** -- three call sites in
  `dreamvm-distribution::router` (`Send` / `SendSender` /
  `RegSend`) plus `DreamNode::drain_pending_nodeups` all had the
  same broken shape: `table.send(target, msg)` + push to
  `pending_wakeups`, never flipping the target's status. The
  scheduler's signal-wakeup drain only wakes `Runnable`/`Exiting`
  processes -- a parked pg receiver stayed `Waiting` and the
  nodeup / discover / sync message rotted in its mailbox. The
  helper now enqueues + flips `Waiting -> Runnable` + queues the
  wakeup, mirroring the in-slot `op_send` `ctx.wakeups` shape
  and the existing `Scheduler::deliver_to_mailbox` pattern for
  socket / port deliveries. OTP analogue:
  `erts_queue_message` raises `ERTS_PROC_LOCKS_NEED_WRITE`
  atomically with the mailbox push.

- **`distribution`: accommodate erly `NodeDownReason::
  SendNetTickFailed`** which upstream changed from a unit variant
  to a struct variant. Pattern matches `{ .. }` and keeps the
  existing `NodeDownCause` mapping intact.

Verified: pg's `handle_info({nodeup, Node}, _)` now fires the
discover send; the discover travels via dist, the remote pg
receives via `RegSend`, fires `handle_discover`, casts
`{sync, ...}` back. The Remote map converges across the 3-daemon
mesh. 36k+ remote-pid sends from pg per test run (versus 0
before), confirming the mesh is alive end-to-end.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate;
  temporary-pending-convergence onto erly's OTP-service hosts.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host` +
  `erly-io-lib`; DREAM keeps the thin registration / dispatch wrapper.
- **Acceptance = representative committed LiveView fixture, DB-free,
  3 real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three
  `dreamvm-cli` processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Known landmines

Surface when a phase reaches them. Full detail in `backlog.md`
*BEAM-compat bugs (substantial substrate)*:

- `apply_fun` cannot park on closure-side receive. All
  iterator-shaped `lists:*` + `maps:*` HO intercepts have been
  dropped this round (their `.beam` user-module bodies use the
  regular CallFun path, no apply_fun barrier). The substrate fix
  remains needed for `maps:update_with/{3,4}`, `ets:foldl/foldr`,
  and the telemetry intercept removal.
- `bs_get_integer2` Unaligned deferral on sub-byte boundaries.
- `telemetry:*` no-op intercepts -- Phoenix handlers silently never
  fire. Blocked on `apply_fun` trap+resume.

Phase 7 prep (no blocker, just sequencing): cold-start benchmark
harness for Z4, perf workload definition.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; closed tasks built the
foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | (done; setup + batches 1-5) |
| 3 -- OTP boot | (done; empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | (done; empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | (done; empirical loop, Phoenix leg) |
| 6.1 -- daemon endpoint bind | (done; g1a_endpoint_listens_on_each_node) |
| 6.2 -- HTTPS endpoint bind | (done; G1a TLS handshake green) |
| 6.3 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Recent discoveries

Distilled to the durable points; older arcs pruned (the git log is
the canonical narrative).

- **3-daemon GET / flakiness was a Tracker.Shard storm symptom,
  not multi-daemon contention.** Two BIF coverage gaps (process_
  info `error_handler` key + lookup_element on bag/duplicate_bag)
  caused Phoenix.Tracker.Shard's heartbeat to storm under
  supervisor restart; the storm produced sporadic 0-byte HTTP
  responses on the GET / path and obscured the real state of the
  WS substrate. With both BIFs fixed, GET / is 5/5 reliable; the
  remaining test failure is the WS phx_reply leg.

- **`erlang:process_info(self(), :error_handler)` is on Elixir's
  hot path.** `Code.can_await_module_compilation?/0` reads this
  field as the trigger downstream of `Inspect.impl_for/1` /
  `Enumerable.impl_for/1` / `Code.ensure_compiled/2`. Returning
  badarg on the unknown key cascades through protocol dispatch
  in every Elixir-aware process. The OTP default `{:error_
  handler, :error_handler}` makes the predicate return `false`,
  which is what runtime processes need (do NOT wait for the
  compiler).

- **`ets:lookup_element/3` shape depends on table type.** OTP
  returns a single value for set / ordered_set, a LIST for bag /
  duplicate_bag (one entry per matching object). Elixir's
  `Registry.dispatch` on `{:duplicate, _}` registries pipes the
  result straight into `Enum.reduce/3` without `List.wrap()`,
  so a bare tuple on the duplicate_bag path raised
  `Protocol.UndefinedError` for Enumerable inside
  `Phoenix.PubSub.dispatch`.

- **`Inspect.Reference.inspect/2` raises ArgumentError under the
  Phoenix logger crash translator.** Cosmetic on its own (logger
  drops the crash report), but blindfolds substrate work -- the
  WS phx_reply EOF investigation needs a clean daemon log.
  Either DREAM's `Ref::Display` produces something that the
  Elixir impl's `[?#, ?R, ?e, ?f] ++ rest` pattern-match
  doesn't accept, or `IO.iodata_to_binary(rest)` fails on a
  non-codepoint. Investigation queued.

ADR 0012 (Rust-AC sunset) remains parked; the original "purely
subtractive" framing was too optimistic because the Rust
`ApplicationController` is plumbed unconditionally into
`ProcessBifCtx::application` and `dispatch_application_controller`
intercepts `application_controller:*` regardless of the OTP/Rust
selector. A real sunset needs to remove the intercept, repoint
`seed_sys_config` / `seed_app_env` to write into OTP's `ac_tab`
via `ets:*` directly, and ensure `application_controller.beam`
end-to-end owns the gen_server protocol. Sequence behind closing
G1b.

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when a Phase 3 iteration drives `file_server_2`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift are
expected -- accommodate minimally on the dreamvm side, do not fix erly,
route genuine erly concerns to the erly workspace. The erly-prep this
program assumes (`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib`
consumption) is coordinated through the erly workspace.

**Verify erly-prep before consuming new erly surface.** Phase 0 (BIF
dispatch) was DREAM-only -- started regardless of erly. Before pulling
new erly surface, confirm the erly-prep actually landed on erly `main`
(check erly's `docs/process/plan.md` *Last completed* / erly `main`;
do not assume the prep is in place from this plan alone).

## Post-v0.5 (where this leads)

Not v0.5 scope; named here so the fresh agent has the trajectory:

- **North star: pure-Rust DREAM** via the `NodeSubstrate` seam (ADR
  0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`). erly's OTP-service hosts
  become generic over a trait DREAM implements; the Cargo-feature
  build that excludes the OTP-interp boot path is the single
  pure-Rust binary.
- **v0.6+ hardening**: multi-tenant primitives, cluster ops, full
  observability stack, JIT Tier 2 + ThroughputPolicy (deferred from
  v0.5; the LiveView workload is IO/latency-bound). See
  `docs/design/02-roadmap.md` *v0.6+*.
- **1.0 stability commitment** per ADR 0007: triggers on stable
  production-shape use + >=1 external consumer + ~3 months API soak.
  v0.5 is the first 1.0-eligible milestone.
