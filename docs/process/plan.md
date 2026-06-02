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
| 5 -- Phoenix + bandit boot | DONE | the acceptance app at `acceptance/phoenix_app/` boots; the HTTPS endpoint listens on the per-node port; PubSub + Presence are registered cross-node. Iter-8 commit drops `#[ignore]` from `phase5_phoenix_boot.rs`. | the acceptance app source + `acceptance/phoenix_app/lib/` |
| 6 -- G1b assertions | gate | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) flip from `#[ignore]`-d to passing (task #25) | `crates/dreamvm-acceptance/tests/cluster.rs` |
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

**Phase 6 -- G1b assertions.** Phase 5 closed at iter 8; Phase 6.0
(daemon auto-start of OTP applications) has landed. The next milestone
is the 4 G1b live-endpoint assertions in
`crates/dreamvm-acceptance/tests/cluster.rs`
(`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`,
`g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`).
These run against three real `dreamvm-cli daemon` OS processes with
`--start dream_acceptance` or `[boot] start_apps = ["dream_acceptance"]`
in their `dream.toml` (`just acceptance`); each is currently `#[ignore]`-d
and will be dropped one by one as the live-endpoint surface comes online.

**Definition of done (Phase 6):** the 4 G1b tests flip from
`#[ignore]` to passing under `just acceptance`.

## Up next

**Phase 6.1 -- G1a endpoint-listens assertion.** The G1a cluster
acceptance tests pass today; Phase 6.1 adds an "expect the Phoenix HTTPS
endpoint listens on the per-node port" assertion to G1a so the acceptance
harness verifies the acceptance app is actually serving HTTPS after daemon
boot (not just booted). This requires binding the Phoenix Bandit endpoint
in the daemon, which is a separate step from just booting the app tree.

After that lands, the four G1b probes follow the Phase 5 shape --
one assertion at a time, dropping `#[ignore]` as the substrate
work for telemetry / re:import / logger:macro_log / apply_fun park
/ raise_exception watermark lands per backlog *substantial
substrate*.

## Last completed

**Phase 6.0 -- daemon auto-start of OTP applications.** Wires the
Phase 5 in-process boot path into `dreamvm-cli daemon`. Config surface:
`dream.toml [boot] start_apps = ["dream_acceptance"]`; CLI surface:
`--start <app>` (repeatable, CLI apps appended after file apps,
deduplicated). The daemon builds an in-memory `BootScript` whose
instructions are one `BootInstruction::Apply` per `start_apps` entry
calling `application:ensure_all_started/<app>`, prepended by
`KernelProcess(logger_server)` when no `--boot` script ran first (same
preamble as the Phase 5 probe). Gated by `otp-interp-boot`; feature-off
build emits a loud error rather than silently ignoring the list.
Integration test `daemon_start_flag_boots_acceptance_app_and_exits_cleanly`
in `crates/dreamvm-cli/tests/integration.rs` skips when the acceptance
fixtures are not built; runs green when they are. G1a endpoint-listens
assertion deferred to Phase 6.1 (requires Bandit to bind its HTTPS port,
a separate step from booting the app tree).

- **`ProcessTable::is_alive` exhaustive match + spawn_opt atom
  build** (`5f103c5`). `is_alive` now matches all `ProcessStatus`
  variants exhaustively so a new variant fails to compile rather
  than silently classifying as not-alive. `bif_spawn_opt_2_inner`'s
  throwaway `AtomTable::default()` interns drop in favour of
  direct `AtomIndex::pack(Atom::from_utf8(...), 0, 0)`; the packed
  bits are never read off the `SpawnIntent` so the throwaway table
  was dead state.
- **`splice_autoloaded_module` helper** (`8baec01`). The four
  autoload-during-dispatch sites in `apply_fun_inner` /
  `dispatch_loop` open-coded the same two-step splice. Centralise
  via a helper that defers to `splice_and_track_loaded` so the
  autoload-during-dispatch path is symmetric with the explicit
  `code:ensure_loaded` arm -- both routes now push to
  `loaded_modules` so peers see the autoloaded module without
  re-autoloading on first touch.
- **`rand:*` per-process state** (`6750731`). The iter-46 PRNG was
  thread-local, so time-sliced processes shared the seed and stepped
  each other's stream. State moves to `Process::rand_state` as
  `Option<[u64; 4]>`; the BIFs become `wants_process = true` and
  live in `PROCESS_BIF_REGISTRY`. Lazy seeding mixes pid hash with
  system time so two unseeded processes started in the same
  nanosecond still observe independent streams. Narrow OTP
  divergence: `erlang:get(rand_seed)` returns `undefined` (state is
  on `Process`, not in pdict) -- documented in `rand_mod`'s module
  doc; the stream itself is per-process and migration-safe.
- **`spawn_opt(F, O)` `SpawnIntent::BadArityFun`** (`91aff1f`).
  Promotes `SpawnIntent` from a struct to an enum with `Mfa { ... }`
  and `BadArityFun { closure }` variants. The arity-N fun path no
  longer encodes as a synthetic `erlang:apply(Fun, [])` intent
  (which exits with `noproc` if `erlang.beam` isn't preloaded); the
  scheduler builds `{badarity, {Fun, []}}` and exits the child on
  its first slot. Parent still observes a real pid; observers see
  EXIT / DOWN through the regular propagation path.
- **`op_call_fun` / `op_call_fun2` dedup** (`e8069fa`). Two ~160-
  line dispatch bodies differing only in fun-Term source, trace-
  on/off, and autoload-label string. Factored into a single
  `dispatch_call_fun_term(fun_term, arity, label, trace)`; each
  opcode handler shrinks to fetch-the-closure + delegate. Trace
  output and autoload-signal labels stay byte-identical.
- **`erts_internal:map_next/3` iterator-protocol primitive**
  (`dfb1f99`). Native implementation in
  `dreamvm-bif-maps::erts_internal` of the BIF that backs
  `maps.beam`'s `iterator/1` / `next/1` / `to_list/1` and the
  user-module body of `maps:fold/3`. Iterator mode emits the
  nested-tuple chain `{K_0, V_0, ... {K_n-1, V_n-1, none}}`; list
  mode prepends `[{K, V}, ...]` onto the accumulator. The companion
  step of dropping the `maps:fold/3` HO intercept regressed the
  c4 / g1d supervisor fixtures (restart_timeout from the maps.beam
  fold body's reduction cost), so the intercept stays in place
  pending a profile of the supervisor scenario; the BIF itself
  ships standalone as a strict surface addition.

Per the backlog re-classification stewardship from the prior
session, all five fixes ship as discrete commits with the relevant
backlog entry deleted (the git log carries the history) -- the
"backlog actually shrinks" invariant holds.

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

- `apply_fun` cannot park on closure-side receive (HO BIFs trap
  on `WaitingForTimeout` / `WaitingForMessage`).
- `bs_get_integer2` Unaligned deferral on sub-byte boundaries.
- `Term::Repr::Cons` recursive auto-derived `Drop` -- ~50k-element
  list crashes the VM on cleanup.
- `telemetry:*` no-op intercepts -- Phoenix handlers silently never
  fire.
- `logger:macro_log` short-circuit -- Phoenix's `LoggerJSON` /
  `:logger_std_h` silently never fire.
- `re:import/1` returns a never-matching `mp()` -- Elixir regex
  literals fail to match.
- `maps:fold/3` user-module bypass -- map iterator protocol missing.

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
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Recent discoveries

(empty)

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
