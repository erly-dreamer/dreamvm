# DREAM plan

The rolling-resolution plan. Forward-looking. Detail decreases with
distance from *Now*.

See `loop.md` for how to update this file. Per ADR 0005, per-crate
detail lives in `docs/crates/<name>.md`; this doc names work units and
points at the canonical detail rather than duplicating it.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate, with "Phoenix boots" assumed to
fall out near the end. Running the *real* provisioned Phoenix tree (OTP
28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise: **booting a real
Elixir/Phoenix OTP application is "the rest of being a real BEAM node"
-- a substrate program, not a test flip.**

That earlier chunk work *landed and is green* -- it built the BEAM-node
half: the 3-node TLS distribution cluster, EPMD registration, mesh
formation, crash/nodedown at the dist-link level, on-demand code loading
from disk, the unified single-scheduler run-loop with BIF trap/resume,
the Rust `application_controller`, pg cross-node convergence, and the
G1a cluster-formation acceptance. None of that is discarded; it is the
foundation this program builds the boot path on top of. The old chunk
list and its per-chunk landings are recoverable from git history.

What that work surfaced -- and what this rebuilt plan is ordered around
-- is the boot path itself: no file I/O at all, a BIF-dispatch shadowing
bug, and the iterative Elixir + `:logger` + Phoenix/bandit runtime boot.
This plan supersedes the chunk model with a **prereqs-first
boot-substrate program** (Phases 0-7), written against settled
erly-prep assumptions: consume `erly-io-lib`, do file I/O via an erly
file-host, and (long-term) consume erly's OTP-service hosts via the
`NodeSubstrate` seam. See ADR 0011 (dual application-controller) and
`docs/stewardship/erly-boundary.md`.

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash/nodedown at the dist-link level, on-demand code
loading from disk (error_handler auto-load hook + `code:*` BIFs + daemon
CodePath), the unified single-scheduler run-loop (reductions + BIF
trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol), pg
cross-node convergence, and the **G1a** cluster acceptance (formation +
crash handling across 3 real OS processes over mTLS). The cluster
acceptance passes.

**Phase 0 dispatch foundation (task #71)** landed: BIF-precedence is
unified across all cross-module dispatch sites (`CallExt` /
`CallExtOnly` / `Apply` / `ApplyLast` / `CallFun` / `CallFun2` external
fun / `apply_fun` external / the `erlang:apply/3` intercepts), so an
auto-loaded `.beam` whose body is `erlang:nif_error(undef)` (the C-BIF
stub shape) never shadows a registered native BIF. `dreamvm` exposes
`build_bif_table` as the canonical builder and the daemon adopts it (so
`lists:*` / `maps:*` / `crypto:*` / `inet:*` / `ssl:*` / `jiffy:*` /
`logger:*` are wired in the daemon, not silently absent). Env-gated
dispatch instrumentation (`DREAMVM_TRACE_DISPATCH=1`) emits
`bif` / `process_bif` / `user_module` / `autoload` / `undef` decisions
to stderr -- the Phase 3-5 boot-loop instrument. Regression matrix:
`crates/dreamvm-sched/tests/bif_precedence_over_stub.rs` exercises all
seven precedence-bearing sites against a real `.beam` stub fixture
compiled by the mise-pinned OTP 28.3 `erlc`.

## What blocks the Phoenix headline (verified)

1. **No file I/O.** `file:read_file` / `file:consult`, `prim_file:*` ->
   `undef`. `application:load/1` reads the `.app` via `file:consult`, so
   `ensure_all_started` dies immediately.
2. **The Elixir + `:logger` + Phoenix/bandit runtime boot** on top,
   iterative: each boot attempt surfaces the next missing OTP/Elixir
   C-BIF.

## The empirical loop (Phases 3-5)

The middle phases are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next `undef` -> implement -> repeat**
loop. The instrumentation (Phase 0) is what makes it tractable: an
env-gated dispatch trace that logs every `undef` / shadow with M:F/A +
the dispatch site, so each iteration names its own next target. Drive
the boot, read the first failure, implement the missing primitive
(survey-driven where the survey covers it), re-drive. Single stream; one
missing primitive at a time.

## Verification gate (the tag bar)

The headline tags only when the real 3-node Phoenix acceptance passes on
the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **6 G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS (the G1a harness, already
pre-wired): LiveView mount over HTTPS, cross-node PubSub broadcast,
cross-node Presence diff, rolling hot reload with no dropped session,
plus the two carried cluster assertions. No in-process "3 logical nodes"
shortcut (mock-the-VM anti-pattern).

---

## Now

**Phase 2 -- Dual-impl scaffolding + BIF gap-fill.** The scaffolding
half has LANDED:

- **`[boot] controller = "otp" | "rust"`** in `dream.toml` (default
  `"otp"`, ADR 0011): `dreamvm-config` parses + validates eagerly
  (unknown values are a loud `BadBootController`), resolves into
  `VmConfig::boot.controller`.
- **`BootExecutor`** in `dreamvm-sched::boot_executor` (behind the
  `otp-interp-boot` Cargo feature, default on; the pure-Rust single-
  binary build excludes it). Implements `BootContext` against a live
  `Scheduler`: `primLoad` -> `ensure_module_loaded` per module,
  `kernelProcess` -> spawn + `register_name`, `apply` -> spawn + drive
  `run_one` until the target pid reaches a terminal state. End-to-end
  proof via `tests/boot_executor.rs` against real `erlc`-compiled
  `.beam` fixtures (happy path, NoFile, apply-crash, kernel-process
  registration).
- **Daemon dispatch** in `dreamvm-cli`: new `--boot` flag, the daemon
  parses the `.boot` and runs the executor when
  `controller = "otp"` (default). `controller = "rust"` is a no-op
  (existing flow). When the feature is compiled out *and* the file
  asks for the OTP path, the daemon refuses loudly rather than
  silently falling back.

What remains in Phase 2:

- **Survey-driven BIF gap-fill** -- the 18 OTP bootstrap modules + the
  10 named gaps (persistent_term, erts_code_purger, erl_prim_loader,
  io_lib_format [-> `erly-io-lib`], monitor/3 alias, send/3 noconnect,
  cancel_timer/2 opts, ETS completeness, code-loading pipeline,
  processes_iterator). A parallel Elixir-side BIF audit runs alongside
  (Elixir's `:elixir` / `:logger` deps are not in the OTP survey).

## Last completed

**Phase 1 -- File I/O, erly-first (task #70).** Landed across four
chunks:

- **1A**: `dreamvm-bif-erlang` consumes `erly-io-lib`; the in-tree
  `io_format.rs` control-sequence subset (~1000 lines) deleted. The
  boot-path `io:format` / `io:fwrite` BIFs now render through the
  complete oracle-tested OTP port. Float / pretty-print / `~p` /
  `~w` / `~s` gaps closed.
- **1B + 1C**: new `dreamvm-bif-file` crate (layer 6) ships the
  boot-path BIFs the `application:load/1` disk traversal needs:
  `prim_file:read_file/1`, `prim_file:read_file_info/1`,
  `prim_file:list_dir/1`, `prim_file:get_cwd/0`, `prim_file:set_cwd/1`,
  and `erl_prim_loader:read_file/1` (with the gen_server bare-`error`
  collapse). Backed by `erly-file-host-core`'s `fs_ops` + `posix`
  modules (consumed directly without the `FileHost` gen-call routing;
  that machinery is post-v0.5 north-star work alongside the
  `NodeSubstrate` impl on DREAM's process table). Wired into
  `dreamvm::build_bif_table`. Erly side exposes `fs_ops` + `posix` as
  pub modules in a paired commit.
- **1E + 1F**: end-to-end proof + posix-taxonomy oracle. New fixture
  `file_bif_test.beam` drives each BIF from interpreted Erlang;
  integration tests in `dreamvm::tests` stage real on-disk `.app`
  files and assert the BIFs reach BEAM with the right reply shape.
  Posix-envelope coverage extended to `enoent`, `eisdir`, `enotdir`,
  and the bare-`error` collapse across multiple error kinds.

Deferred to Phase 3-5 (engineering reason: not on the Phase 1 DoD
critical path): `file_server_2` registered process, the streaming
`file:open`/`read`/`pwrite` surface, lazy-loading
`file.beam` / `file_server.beam` / `prim_file.beam` /
`erl_prim_loader.beam`, async file I/O off the scheduler thread, and
the `FileHost` + `NodeSubstrate` consumption path. The full
`prim_consult` interpreted leg (`erl_scan` + `erl_parse`) lights up
when the empirical Phase 3 boot loop loads kernel/stdlib.

## Up next

Phase 2 gap-fill, ordered by the **survey at
`docs/process/phase2-bif-survey.md`**. 18 OTP preloaded modules
inventoried; 9 walked before `application:start(kernel)` returns;
~35 distinct missing BIFs on the boot-critical path.

**Batches 1-5 landed.** Coverage of the survey's prioritized list:

- Batch 1: pure `erlang:*` -- `atom_to_list/1`, `list_to_atom/1`,
  `integer_to_list/1`, `iolist_to_binary/1`, `display/1`,
  `nif_error/1,2`.
- Batch 2: scheduler-state-aware `erlang:*` --
  `erlang:module_loaded/1`, `erlang:system_info/1` (closed key
  set; unrecognised key falls through to `undef`). Added
  `dispatch_runtime_bif` in `dreamvm-interp`, the sibling of
  `dispatch_code_bif` / `dispatch_application_controller`.
- Batch 3: `ets:insert_new/2`, `ets:all/0` (atomic insert-if-absent
  + visible-table enumeration; both used by `code_server` and
  `global`).
- Batch 4: module-loading pipeline -- `erlang:prepare_loading/2`,
  `erlang:has_prepared_code_on_load/1`, `erlang:finish_loading/1`,
  `erlang:finish_after_on_load/2` (the last as a no-op stub --
  on_load semantics deferred per the `dreamvm-code-server` scope
  doc).
- Batch 5: process attrs + GC + purge --
  `erlang:group_leader/0,2`, `erlang:garbage_collect/0,1` (no-op
  stubs), `erts_internal:purge_module/2` (v0.5 simplification: no
  old-gen tracking yet). `Process::group_leader: Option<ErlPid>`
  field added. `dispatch_runtime_bif` widened to handle
  `erts_internal:*` alongside `erlang:*`.

**Remaining survey gaps** (lower-priority / specialised):

- `erts_internal:request_system_task/4` -- async system-task
  primitive. Not on the simplest boot path; the Phase 3 empirical
  loop will surface specific call sites.
- `erl_prim_loader` process protocol -- ARCHITECTURAL, not a BIF
  gap. The `BootExecutor` pre-seeds primLoad modules so `init`
  never invokes the loader gen_server; if Phase 3 surfaces a real
  invocation, the fix is to boot the loader process itself
  (`erl_prim_loader.beam` is on the preloaded set).
- Various `erlang:system_info/1` keys the empirical loop will
  surface (currently a closed set; unknown keys raise `undef`).

**Architectural follow-up (Phase 3 blocker):** the OTP-path
executor's per-`apply` spawn diverges from OTP's "apply inline on
`do_boot`" semantics (`self()` identity + `trap_exit`); the fix is
to drive apply directives through an `init`-like long-lived
process (or load + use the real `init.beam`). Captured in
`crates/dreamvm-sched/src/boot_executor.rs` rustdoc.

## Soon

**Phase 3 -- OTP kernel/stdlib boot (empirical loop).** The daemon
drives `application:load` (real `file:consult` from Phase 1) +
`ensure_all_started(kernel / stdlib / sasl)` in dependency order via the
OTP path. Boot -> observe undef -> implement -> repeat.

**Phase 4 -- Elixir + `:logger` boot (empirical loop; the long pole).**
Same loop, on top of a booted OTP. The Elixir runtime + `:logger`
surface the bulk of the missing C-BIFs.

**Phase 5 -- Phoenix + bandit boot (empirical loop).** Same loop, on top
of a booted Elixir. Endpoint supervisor, PubSub, Presence, bandit HTTP.

## Eventually

**Phase 6 -- the 6 G1b assertions (task #25)** on the real binary (the
verification gate above). The G1b harness is pre-wired; flipping the
`#[ignore]`d assertions on once the app boots is a small change.

**Phase 7 -- release close-out.** G2 smoke personas (task #26); Z4 perf
(task #31, gates the tag, `<=1.5x` C BEAM + cold start); Z5
release-readiness walks (task #32); Z6 tag (task #33). Plus the quality
tail: pg churn hardening (#59), K1 robustness follow-ups (#62),
match-spec `==` loose-equality verify/fix (#64), pdict-through-HO-BIF
visibility (#69), async-IO delivery hardening (#35).

See `docs/design/02-roadmap.md` for the milestone arc and the north star
(post-v0.5 pure-Rust DREAM = erly's OTP-service hosts on `NodeSubstrate`
+ DREAM's VM substrate).

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; the closed tasks built
the foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | #72 setup (boot executor + selector -- scaffolding LANDED); survey gap-fill (open) |
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26 (G2), #31 (Z4), #32 (Z5), #33 (Z6), #59, #62, #64, #69, #35 |

Notes:

- **#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
  the empirical loop itself; it spans Phases 3-5 and is not a single
  chunk. Its setup (the OTP path's boot executor + selector) is Phase 2.
- **#71** was Phase 0 -- the prerequisite for #72 (a shadowed native
  BIF would have derailed every boot iteration). Landed; see "what
  already works" above.
- **#70** is Phase 1 -- the prerequisite for Phase 3 (`application:load`
  needs `file:consult`).
- **#35** (async-IO hardening) and **#62** (K1 follow-ups) are not on
  the boot critical path; they sit in the Phase 7 quality tail.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate; it is
  temporary-pending-convergence onto erly's OTP-service hosts, not a
  permanent fork.
- **File I/O + io_lib are erly-first** (`docs/stewardship/erly-boundary.md`):
  consume `erly-file-host` + `erly-io-lib`; DREAM keeps the thin
  registration / dispatch wrapper. DREAM-native is a documented fallback
  only if the erly-first route cannot absorb the headline schedule.
- **JIT Tier 2 -> v0.6; ThroughputPolicy -> v0.6.** The headline is
  functional; the LiveView workload is IO/latency-bound. Measure on
  Tier 1 / LatencyPolicy; revisit on a real miss.
- **Acceptance = representative committed LiveView fixture, DB-free, 3
  real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three `dreamvm-cli`
  processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Deferrals (engineering reasons in scope docs)

Tier 2 JIT, ThroughputPolicy (above). Not on the boot critical path:
`erlang:error/3` EEP-54; dist malformed-peer-reason validation
(multi-tenant/v0.6); send-to-registered-port delivery; remote-process
stacktrace; `binary_to_term [safe]` (multi-tenant/v0.6); Port
serialization (V4_PORT_EXT); `phash2` for funs/resources;
`Signal::Down` producer; `io:format` `~p` / `~g` + group-leader polish.
**Perf/scale -> v0.6:** X-register file scale (NaN-boxing / tagged
pointer rep) and true multi-scheduler execution (v0.5 is
single-scheduler + K1 trapping; multi-core matters for the perf number,
not the gate).

## North star (post-v0.5; documented, not built)

The pure-Rust single-binary DREAM = **erly's OTP-service hosts (on the
`NodeSubstrate` seam) + DREAM's VM substrate.** The Rust OTP services
(supervisor / gen_server / `application_controller` logic) converge into
erly over time; `dreamvm-application` is temporary-pending-convergence.
DREAM's scheduler/process-table implement `NodeSubstrate`; the
Cargo-feature build that excludes the OTP-interp boot path is the
single-binary build. Also long-term: migrate pure BIF computation
(lists/maps/binary/string/crypto) into erly with DREAM keeping
dispatch/cost wrappers. See ADR 0011, `docs/stewardship/erly-boundary.md`,
`docs/crates/dreamvm-node-substrate.md`, and `docs/design/02-roadmap.md`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift (removed
variants / new fields / changed sigs) are expected -- accommodate
minimally on the dreamvm side, do not fix erly, route genuine erly
concerns to the erly workspace. The erly-prep this program assumes
(`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib` consumption) is
coordinated through the erly workspace.

**Verify erly-prep before Phase 1.** Phase 0 (BIF dispatch) is
DREAM-only -- start it regardless of erly. Before Phase 1+, confirm the
erly-prep actually landed on erly `main`: the `erly-node-substrate` trait
crate + `impl NodeSubstrate`, `erly-file-host`, and that `erly-io-lib` is
consumable. Check erly's `docs/process/plan.md` *Last completed* / erly
`main`; do not assume the prep is in place from this plan alone.

## Recent discoveries

Surfaced during the Phase 1 buildout; none block Phase 2, but worth picking up
when the related areas are next in scope:

- **`dreamvm-term::float_fmt` retirement is blocked by a layer cycle.** The
  Phase 1 scope doc called for retiring `float_fmt` on contact with the
  `erly-io-lib` adoption, but `Display for Term` routes through `float_fmt`
  in `dreamvm-term`, which is below `dreamvm-etf` (which depends on
  `dreamvm-term`). Routing `Display` through `erly-io-lib` would need
  `dreamvm-term -> dreamvm-etf -> erly-io-lib`, a real cycle. The
  `io:format` boot-path consumer already uses the erly renderer (which is
  what Phase 1's DoD needed); retiring `float_fmt` proper needs the
  `Display` impl moved up the layer stack first. Logged in
  `docs/crates/dreamvm-bif-erlang.md`.
- **`prim_file:get_cwd/0` calls `std::env::current_dir()` directly** rather
  than `erly_file_host_core::fs_ops`, because `fs_ops::get_cwd` takes a
  `FileRoot` and the daemon has no sandbox. A tiny leak of file-host
  semantics into DREAM; the clean fix is an erly-side `fs_ops::cwd_raw()`
  helper. Not on the boot-path critical path.
- **Phase 1's "application:load reads a real .app off disk without undef"
  DoD is only verified at the BIF level.** The full traversal
  (application_controller -> prim_consult -> erl_scan/erl_parse) lights up
  in the empirical Phase 3 boot loop once kernel/stdlib are lazy-loaded.
  The `phase1_*` tests in `dreamvm::tests` prove the BIF surface end to
  end from interpreted Erlang; the interpreted `erl_scan`/`erl_parse` leg
  is Phase 3's surface.
- **`prim_file:set_cwd/1` has no body-level test.** The dispatch wiring +
  path extraction are covered by the other tests; the actual `std::fs`
  call is not, because `set_cwd` mutates global process state and would
  race with parallel test execution. Acceptable at v0.5 (the body is a
  one-line `std::env::set_current_dir` + `io_error_to_posix` mapping --
  both exercised elsewhere); revisit if a real consumer surfaces.

## Open questions

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when Phase 1 lands.
