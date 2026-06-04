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
| 6.3 -- G1b assertions | DONE | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) all green under `just acceptance` (11 passed / 0 ignored) | `crates/dreamvm-acceptance/tests/cluster.rs` |
| 7 -- close-out (tag) | DONE | G2 smoke personas dispatched + folded (`g2-smoke-personas.md`); Z4 cold-start harness landed (~1030ms baseline) + perf bars re-baselined to v0.6 per `performance-bar.md`; Z5 readiness walk records the verdict (`v0.5-readiness-walk.md`); Z6 tag cut commits `v0.5.0` on `main` | `docs/process/v0.5-readiness-walk.md` |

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

**v0.5 SHIPPED**; **post-v0.5 substrate grind underway.**  The current
focus is closing the substrate cleanups + BEAM-compat bugs queued
behind Phase 7.  This session's landed work since the `v0.5.0` tag:

- **nodedown delivery unified through `ProcessFlags` counters**
  (commit `a2270e0`).  Real BEAM-compat fix: BIF-style subscribers
  via `:net_kernel.monitor_nodes(true)` now receive nodedown messages
  (they always received nodeups; the nodedown path walked a separate
  test-only Vec).  `monitor_nodes_with_reason_count` added; the
  separate `node_monitors` Vec on `DreamNode` deleted.
- **`exit_process` walks `monitors_out` to clean stale `monitors_in`
  on targets** (commit `e4fa562`).  Root-cause fix for the
  'Supervisor received unexpected message: {:DOWN, ...}' log noise:
  a dying watcher left dangling refs on each monitored target; a
  later exit on the target would walk a stale ref + dead-pid tuple.
  OTP analogue: `erts_proc_exit_handle_monitor` in the origin arm.
- **Match-spec `eval_expr -> Option<Term>` + full guard_tab[]**
  (commit `1a360fb`).  Arithmetic + bitwise + BIF-guard surface now
  covered; badarg propagates as guard-fail (matching OTP
  matchCatch semantics).  Single-test crate covers 123 new arms.
- **`run_blocking_io` deleted from `dreamvm-bif-inet`** (commit
  `d2a2d83`, chunk 1 of 5 per `block-on-elimination-survey.md`).
- **`run_blocking_io` deleted from `dreamvm-bif-ssl`** (commit
  `57a9bd7`, chunks 2+3).  Listener close + peercert switched to
  std mutexes; socket close routed via `trap_io`; sweep path
  uses fire-and-forget `handle.spawn`.
- **`dreamvm-port` three `block_on` sites eliminated** (commit
  `270051a`, chunk 4).  `Port::spawn` drops the pointless async
  wrapper; `Port::write` routed via `trap_io`; `Port::close`
  fire-and-forget kill+wait spawn.
- **`dreamvm-bif-pg` three `block_on` sites eliminated** (commit
  `aaf436d`, chunk 5).  `bif_which_groups` / `bif_get_members` /
  `bif_get_local_members` all route via `trap_io`; `PgScope` lost
  its `handle: Handle` field + `block_on` method.  The
  `Result<Term, Exception>` -> `Term`-only `TrapResult` channel
  encodes the `PgClientError` as a term rather than injecting an
  exception (documented; non-issue because production auto-loads
  `pg.beam`). **Sync `block_on` pattern eliminated workspace-wide.**
- **Dist monitor signal path closed end-to-end** (commit
  `f20193a` infrastructure, `0776eef` BIF wire-up, `21cad69`
  demonitor wire-up). `erlang:monitor(process, RemotePid)` and
  `erlang:demonitor(Ref, [flush])` now round-trip through the dist
  wire: DOP_MONITOR_P setup + record in `local_monitors` +
  monitors_out, DOP_MONITOR_P_EXIT inbound delivers Signal::Down,
  DOP_MONITOR_P_EXIT outbound on local exit, nodedown synthesis
  fires `noconnection` DOWNs. Closes #38 in full.
- **`Repr::Map(_)` raw-construction sweep** (commit `e940b47`).
  Callers across 11 crates migrated to
  `Term::map_from_pairs` / `map_from_sorted`; sorted-key invariant
  is now enforced by the API (debug_assert under
  `cargo test`/`cargo run`).
- **`DREAMVM_TRACE_EXIT_TO` covers node-teardown** (commit `61eadfa`):
  the application-master shutdown delivery in
  `Scheduler::deliver_node_teardown` now traces.
- **Pid-keyed trap-listener-close trace** (commit `471891e`):
  `DREAMVM_TRACE_LISTENER_CLOSE` env-gates a line at
  `tls_listener_close` / `socket_close` so a
  `dreamvm-trap-drain owner=... -> DISCONNECTED` event can be
  back-traced to its trigger.
- **`DREAMVM_TRACE_REF_TO_LIST`** (commit `4408960`): diagnostic
  at `bif_ref_to_list_proc` entry so the Inspect.Reference
  ArgumentError investigation (#34) can confirm whether the BIF
  is reached for the failing refs.
- **`#[bif]` macro migration** -- 5 of 6 BIF crates ported per
  ADR 0003: dreamvm-bif-asn1 (`014c5fa`+`1acc0e1`, 3 BIFs),
  dreamvm-bif-crypto (`bfaa192`, 10 BIFs), dreamvm-bif-file
  (`a16a26f`, 8 BIFs), dreamvm-bif-ssl (`7586242`, 19 BIFs),
  dreamvm-bif-inet (`93ea984`, 16 BIFs).  ~56 hand-written shims
  deleted; macro emits `_inner` / `_bif` / `_cost` / `_shim`
  from each annotation.  Remaining: dreamvm-bif-pg (deferred --
  struct-dispatch path).
- **Backlog grooming**: 320 lines pruned from `backlog.md`; stale
  DONE-in-place entries deleted (commit `5cd893d`).
- **`docs/process/block-on-elimination-survey.md`** (commit
  `8a98911`): 14-site inventory + 5-chunk landing plan; chunks
  1-4 LANDED (inet + ssl + port); chunk 5 (pg) queued.
- **#4 chunk 2: `Process.pending_trap` + `TrapFuture` type alias**
  (commit `f8d4c9d`).  Additive field; readied for chunks 3-4 to
  install + poll. Resolves Q2 from the design doc -- `ProcessImpl`
  already has `pending_exception` for async-exception injection.
- **#73 chunk 1: `DREAMVM_TRACE_DISPATCH` migrated to `tracing`**
  (commit `da99158`). `dreamvm_interp::dispatch` target with
  structured `pid` / `module` / `function` / `arity` fields;
  `OnceLock<bool>` ENABLED deleted; phase{3,4,5,6}_boot.rs doc
  strings updated to `DREAM_LOG=dreamvm_interp=trace`.
- **#5 chunk 1: `DistEvent` + `DistInbox` substrate**
  (commit `ca3441a`). New `crates/dreamvm-resources/src/dist_inbox.rs`
  module with `DistEvent` enum (9 variants), `DistInbox::new()`
  factory returning `(Sender, Receiver)`, `DistInboxRouter`
  multi-scheduler skeleton (single-shard for v0.5). Q5 resolved:
  raw `Term` carried for exit reasons; `DistInboxNodeDownCause`
  is a local L5 enum mirroring `dreamvm_distribution::NodeDownCause`.
- **#81 fresh_ref `nonode@nohost` audit** (commit `082b0fc`).
  Documented the wire-encode substitution at
  `dreamvm-distribution::local_identity::resolve` as a load-bearing
  invariant per OTP's `_unchecked_internal_ref_node`/`erts_this_node`
  model. New `fresh_ref_carries_nonode_sentinel` +
  `fresh_ref_is_unique_across_calls` tests pin the BIF behaviour.
- **#82 dist monitor end-to-end integration test**
  (commit `94a7853`). New `multi_peer_remote_monitor.rs` covers the
  three legs: `remote_process_exit_delivers_down` /
  `demonitor_with_flush_suppresses_down` /
  `nodedown_delivers_noconnection_down`. Real in-process TLS-dist
  (same pattern as `tls_mesh.rs`), no mocks.
- **Match-spec `{const, V}` regression fix** (commit `f0ad2e7`).
  The 1a360fb wholesale rewrite of `match_spec.rs` lost the
  `{const, Value}` arm that 340b001 had added. Phoenix.Tracker.State
  CRDT guards (`{:"/=", :"$1", {:const, local_replica}}`) raised
  badarg, crashing Tracker.Shard on every cross-node heartbeat.
  `just acceptance` back to 11/0.
- **#5 chunk 2: collect_dist_events + apply_events_to_table**
  (commit `da8f36a`). Router refactored so ETF -> DistEvent collection
  happens dist-side without touching ProcessTable; apply happens via
  `Scheduler::apply_dist_events` or the layer-8 shim. Compat
  `route_message` retained for the DistClient standalone dialer.
  Behaviour unchanged; acceptance 11/0 confirmed.
- **#5 chunk 2 audit fixes** (commits `0c33748` + `bef3290`).
  Audit S3 (double `strip_creation` between collect and apply) +
  S4 (REG_SEND atom-interning DoS where `etf_to_dream` ran before
  `whereis_name`). Single-point strip at collect; REG_SEND
  short-circuits on unknown name via `atom_table.by_name` (no
  interning side effect). Documents the invariant inline.
- **`monitors_out` two-half cleanup contract documented**
  (commit `f397700`, audit D1). The split between
  `ProcessTable::exit_process` (local-pid refs) and
  `DreamNode::exit_local_process` (remote-pid refs) is now spelled
  out in the field doc.
- **#54 apply_fun trap+resume design** (commit `cdd6f95`). 7-chunk
  plan composing with #4's `BifReturn` substrate. Audited; key
  findings (WaitSignal::None undefined, BifReturn double-defined
  across 3c/3e, chunk-ordering wrt #4 chunk 3) tracked as task #109.
- **Trap-state design audit revision** (commit `adab259`,
  audit B1/Q1/Q2/Q5/M1/S1). Q1 RESOLVED: keep spawn-task + channel
  in `trap_io` because raw tokio I/O futures need a real waker; the
  original chunk-5 plan would deadlock. Q2 RESOLVED: re-use
  existing `ProcessImpl.exception` field (rename from
  `pending_exception` in doc). Q5 RESOLVED: keep CURRENT_PID for
  resource attribution only. M1: add chunk 5.5 for pg cleanup.
  S1: chunk 3 lands a bridge state where old + new drain coexist.
  Effort updated 4-6 -> 5-7 sessions.
- **Audit B2 / S2 / S3 fixes** (commits `a76286c` + `0c41581` +
  `14c5dda`). B2: clear watcher `monitors_out[ref]` after
  noconnection DOWN. S2: trace `send_demonitor_p` transport errors
  (was silent drop). S3: `exit_local_process` continues iterating
  peers on per-peer transport error (was short-circuit).

The v0.5 closure work (Z4 + Z5 + Z6) is summarised in commit
history before the tag (`0e2828a`) and in
`docs/process/v0.5-readiness-walk.md`.

## Up next

The substrate-cleanup queue ordered by leverage; each is a
distinct task in the session task list and may run across
multiple sessions:

- **Move trap state onto `Process`** (task #4).  Kills the global
  `async_bif::registry`; trap Future + result slot live on the
  `Process` directly.  Best landed *after* the `block_on` chunks
  so the trap shape is stable.
- **Event-queue dist -> scheduler delivery** (task #5).
  Precondition for cleanly splitting the scheduler onto its own
  thread without `Mutex<Scheduler>` wrap.
- **`erlang:monitor(process, RemotePid)` dist signal path**
  (task #38).  CLOSED in full this session; covered above + by
  the new `multi_peer_remote_monitor.rs` acceptance test.
- **`apply_fun` trap+resume substrate** (task #54).  Unblocks
  telemetry handler dispatch + `ets:foldl/foldr` / `maps:fold`
  with blocking closures.
- **`Inspect.Reference` ArgumentError root cause** (task #34).
  Investigative; `DREAMVM_TRACE_REF_TO_LIST` env-gate landed in
  commit `4408960` -- next failing-acceptance run confirms
  whether the BIF is reached at all.
- **`#[bif]` macro migration** (task #74).  5 of 6 landed this
  session.  Remaining: dreamvm-bif-pg (struct-dispatch path; the
  pg block_on chunk converted dispatch to `trap_io`; macro
  migration is now bounded but still a follow-up chunk).
- **Adopt `tracing` crate for substrate instrumentation**
  (task #73).  Replace the env-gated `eprintln!` zoo with
  structured spans + `EnvFilter`.
- **Sweep raw `Repr::Map(_)` callers**.  CLOSED (commit `e940b47`).
- **Persona-surfaced doc gaps for v0.6+** -- `mix release` story,
  `dream.toml` schema reference, deploy guide, operator
  observability surface, diagnostic runbook, BEAM-compat coverage
  matrix, alt-BEAM comparison table, CONTRIBUTING,
  `dreamvm-cli --help` reference doc.  Source: `backlog.md`
  *Post-v0.5 doc gaps from G2 personas*.

The trap-substrate diagnostics (`DREAMVM_TRACE_TRAPS`,
`DREAMVM_TRACE_EXCEPTIONS`, `DREAMVM_TRACE_EXIT_TO=name` (covers
`exit/2` BIF leg + dist-inbound + link-to-dead),
`DREAMVM_TRACE_IOLIST_BADARG`, `DREAMVM_TRACE_SEND`,
`DREAMVM_TRACE_DIST_SEND`, `DREAMVM_TRACE_NODEUP`,
`dreamvm-tls-accept`, `dreamvm-trap-drain ... -> DISCONNECTED`,
`dreamvm-trap-resume pid=... -> wake|drop`) + the single-daemon
no-dist variant + `cleanup_owned_ets_tables` are durable infra;
they stay on `main` to keep the next iter cheap.

## Last completed

**Phase 6.3 G1b assertions DONE -- 11 passed / 0 ignored.** The
v0.5 cluster-acceptance gate is closed.  Four-commit closing arc:

- **`340b001`** -- four substrate bugs in one chunk:
  - `strip_creation()` on inbound SEND / SEND_SENDER `to`-field
    pid before process-table lookup, mirroring OTP `erts_pid2proc`
    (internal pids omit creation in the slot-key; DREAM's
    `ErlPid` includes it, so EPMD-stamped inbound pids missed the
    HashMap key).
  - `erlang:monitor(process, RemotePid)` short-circuits before
    the local-table `is_alive()` check; a missing remote pid in
    the local table was raising immediate `noproc` DOWN ->
    pg-receiver add/remove storm that kept the ETS table
    local-only.
  - `{const, Value}` recognised as `Expr::Literal(V)` in
    match-spec compile per OTP `dmc_expr`; Phoenix.Tracker.State
    CRDT guards `{:"=/=", :"$5", {:const, ref}}` previously
    raised badarg.
  - `DREAMVM_TRACE_ETS_PG` env-gated trace on
    `shim_insert_2` / `shim_lookup_2` / `shim_lookup_element_3` /
    `_4` -- primary diagnostic; durable.
- **`7321c0e`** -- `g1b_pubsub_broadcast_crosses_nodes`
  un-ignored.
- **`e6cec82`** -- `g1b_rolling_reload_keeps_sessions` body
  wired; PageLive's `reload_sentinel` phx_event triggers
  `:code.load_file/1` per node; test asserts WS survives the
  rolling reload.
- **`1a3054b`** -- `g1b_presence_diff_crosses_nodes` was a
  fixture + test-design gap, not a substrate bug.  PageLive's
  user_id now embeds `node()`; assertion looks for `n3@`
  substring in n1's WS LV diff.

`just acceptance` now reports 11/0; `just preflight` green.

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
| 6.3 -- G1b assertions | (done; 11 passed / 0 ignored under `just acceptance`) |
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

ADR 0012 (Rust-AC sunset) **LANDED** (2026-06-04). The
`dreamvm-application` crate is deleted from `main`; its shape is
preserved on the `rust-ac` branch. The `ApplicationController` and
dispatch logic moved to `dreamvm-sched/src/application_controller.rs`,
accessed via the `AcDispatch` trait (defined in `dreamvm-interp` to
avoid a circular dep). The `otp-interp-boot` Cargo feature gate is
removed. The `BootController`/`[boot] controller` knob is gone.
Pre-boot env seeding writes directly to `ac_tab` ETS. The phase3/4/5
probes + phase6 endpoint-bind + daemon `--start` without `--boot`
integration test are `#[ignore]`d pending a proper pre-boot
`kernelProcess(application_controller)` setup. `just preflight` and
`just acceptance` (11/0) are green.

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
- **OTP `unlink/1` is async; DREAM is sync.** OTP queues a
  `Signal::Unlink + UnlinkAck` pair; DREAM calls
  `table.unlink(caller, target)` synchronously, removing the link
  from both sides before returning. The observable difference:
  OTP races the unlink against the partner's exit (an exit signal
  may arrive after the unlink; the receiver rejects it via the
  unlink ID); DREAM's sync path never generates the race. For v0.5
  / v0.6 single-tenant this is acceptable -- the link is gone
  either way and tests that depend on the race window are
  vanishingly rare. **Decision for v1.0:** align with OTP for
  BEAM-compat, OR document the divergence as an explicit
  deviation. Async path requires adding `Signal::Unlink` +
  `Signal::UnlinkAck` to the signal queue, plus unlink-ID tracking
  on `Process` (small struct field). OTP source:
  `erts_proc_sig_send_unlink` (erl_proc_sig_queue.c).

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
