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

**Phase 3 -- OTP kernel/stdlib boot (empirical loop).** The Phase 2
gap-fill batches (1-5) and dual-impl scaffolding landed; Phase 3 is now
the boot -> observe -> implement -> repeat cycle, instrumented and
addressable. Each iteration is one commit.

**Instrument (1/N landed):**
`crates/dreamvm/tests/phase3_otp_boot.rs::phase3_application_ensure_all_started_kernel`
is the empirical-loop probe -- `#[ignore]`d so `just preflight` stays
green; run with `--ignored` to see the current iteration's surface:

```sh
DREAMVM_TRACE_DISPATCH=1 cargo test -p dreamvm --test phase3_otp_boot \
  -- --ignored --nocapture
```

The probe drives `application:ensure_all_started(kernel)` through the
OTP-path `BootExecutor` against the `mise`-pinned OTP 28.3 install
(every `$OTP/lib/*/ebin` on the code path) and asserts the controller
marked `kernel` running. When the assertion finally goes green the
`#[ignore]` is removed in the same commit and Phase 3 joins the regular
gate; until then each iteration updates the panic message with the
next blocker.

**Iteration 1 surface (current):** the apply returns normally but the
process result is `{error, {kernel, {no_app_resource, kernel}}}` --
DREAM's `application_controller:load_application/1` Rust intercept
(`dreamvm-interp/src/lib.rs::handle_load_application`) short-circuits
bare-atom args with `{error, {no_app_resource, X}}`, so
`application:ensure_all_started/1`'s `ensure_loaded` step never reads
`<otp_root>/lib/kernel-*/ebin/kernel.app` off disk. Phase 1's file BIFs
(`prim_file:read_file` / `erl_prim_loader:read_file`) are in place; the
next iteration wires disk-based `.app` resource resolution into the
intercept and passes the parsed keys to `ApplicationController::load`.

## Last completed

**Phase 2 -- Dual-impl scaffolding + BIF gap-fill.** Two halves landed:

*Scaffolding (Phase 2 2/N + 1/N + earlier):*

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
  `.beam` fixtures.
- **Daemon dispatch** in `dreamvm-cli`: new `--boot` flag, the daemon
  parses the `.boot` and runs the executor when
  `controller = "otp"` (default). `controller = "rust"` is a no-op.
  When the feature is compiled out *and* the file asks for the OTP
  path, the daemon refuses loudly rather than silently falling back.

*Gap-fill batches 1-5 (Phase 2 4/N - 8/N + 9/N fresh-eyes audit):*

- Batch 1: pure `erlang:*` -- `atom_to_list/1`, `list_to_atom/1`,
  `integer_to_list/1`, `iolist_to_binary/1`, `display/1`,
  `nif_error/1,2`.
- Batch 2: scheduler-state-aware `erlang:*` --
  `erlang:module_loaded/1`, `erlang:system_info/1` (closed key
  set; unrecognised key -> `badarg` per OTP). Added
  `dispatch_runtime_bif` in `dreamvm-interp`.
- Batch 3: `ets:insert_new/2`, `ets:all/0`.
- Batch 4: module-loading pipeline -- `erlang:prepare_loading/2`,
  `erlang:has_prepared_code_on_load/1`, `erlang:finish_loading/1`,
  `erlang:finish_after_on_load/2` (no-op stub).
- Batch 5: process attrs + GC + purge -- `erlang:group_leader/0,2`
  (with parent-GL inheritance at spawn), `erlang:garbage_collect/0,1`
  (no-op stubs), `erts_internal:purge_module/2` (v0.5 simplification).

*Remaining gaps deferred to the Phase 3 empirical loop:*
`erts_internal:request_system_task/4`, the `erl_prim_loader` process
protocol (ARCHITECTURAL pre-seed, not a BIF gap), and any unrecognised
`erlang:system_info/1` keys -- the loop will name specific call sites.

*Architectural follow-up (Phase 3 surface):* the OTP-path executor's
per-`apply` spawn diverges from OTP's "apply inline on `do_boot`"
semantics (`self()` identity + `trap_exit`); the fix is to drive apply
directives through an `init`-like long-lived process (or load + use the
real `init.beam`). Captured in
`crates/dreamvm-sched/src/boot_executor.rs` rustdoc; the empirical loop
will surface the first concrete symptom.

**Phase 1 -- File I/O, erly-first (task #70).** Earlier; the 1A+1B+1C+
1E+1F chunks landed `dreamvm-bif-file` (`prim_file:*` + the
`erl_prim_loader:read_file/1` gen_server bare-`error` collapse) backed
by `erly-file-host-core`'s `fs_ops` + `posix` modules, plus
`erly-io-lib` adoption replacing the in-tree `io_format.rs` subset.
End-to-end proof: `phase1_*` tests in `dreamvm::tests` stage real
on-disk `.app` files and assert the BIFs reach BEAM with the right
reply shape; the interpreted `erl_scan`/`erl_parse` half of
`prim_consult` lights up in the Phase 3 loop.

## Up next

The Phase 3 empirical loop is in flight. Iterations 1-5 landed, plus a
design pass that closed six known issues batched ahead of the loop
(`dreamvm_app_master` as a production fixture, `dreamvm_boot_driver` as
the OTP-faithful inline-apply driver, full `AppKeys` coverage, etc.).
The probe is `#[ignore]`d so `just preflight` stays green; each
iteration updates its panic message with the next surface so the diff
names the work.

**Iterations 1-5 (landed):**

1. Probe scaffolded (`crates/dreamvm/tests/phase3_otp_boot.rs`).
2. Disk-based `.app` loading in `handle_load_application` (via the new
   `dreamvm-config::load_app_keys_from_source` helper).
3. `optional_applications` key end-to-end.
4. Probe pre-stages `dreamvm_app_master.beam` (now closed: see "design
   pass" below).
5. `BootExecutor::kernel_process` extracts the returned `{ok, Pid}` /
   `{ok, Pid, _}` / bare `Pid` per OTP `start_in_kernel/5`.

**Design pass (landed in 4 commits between iterations 5 and 6):**

- **Dispatch trace fires on intercepts.** `DispatchOutcome::Intercept`
  added; the three heavy intercept arms in `CallExt`/`CallExtOnly`
  (`application_controller:*` / `code:*` / runtime `erlang:*`) now
  emit it. The trace was previously silent on the boot path because
  intercept arms short-circuited before reaching the bif/user-module
  fallback chain.
- **`dreamvm_app_master.beam` is a production fixture.** Moved from
  `dreamvm-test-fixtures/{sources,fixtures}/` to
  `dreamvm-application/{sources,fixtures}/`; `dreamvm-application`
  exposes `APP_MASTER_BEAM`; `Scheduler::new` lowers + registers it
  via the new `preload_embedded_modules` helper. The probe no longer
  needs to stage from a dev-only crate, and the daemon's OTP-path boot
  is no longer missing the master.
- **OTP-shaped errors from `handle_load_application`.** Returns
  `{error, {Charlist, FName}}` with `file:format_error/1`-style
  reasons (`"no such file or directory"`, `"permission denied"`,
  etc.) so `application:ensure_all_started/1`'s explicit
  `{"no such file or directory", _}` pattern-match
  (`lib/kernel/src/application.erl:386`) actually fires.
- **`AppKeys` covers OTP's full `get_key` surface.** 13 keys end-to-end
  (`id`, `modules`, `maxP`, `maxT`, `registered`,
  `included_applications`, `start_phases` added alongside the existing
  `description` / `vsn` / `applications` / `optional_applications` /
  `env` / `mod`). Batch-closes the iterative "next get_key clause
  raises `{badmatch, undefined}`" surfaces.
- **`BootExecutor` drives a long-lived BEAM driver
  (`dreamvm_boot_driver.beam`).** OTP-faithful inline apply: every
  `apply`/`kernelProcess` directive runs *inline* on a stable process
  with `trap_exit = true`, matching `init.erl::do_boot/2`. The
  previous Rust walker spawned a fresh process per directive --
  `self()` was unstable, `trap_exit` was false. Closes the Phase 3
  blocker the plan named.

**Two pre-existing bugs surfaced + fixed in the same pass:**

- `code:ensure_loaded` intercept didn't splice into `ctx.module_table`,
  so a same-slot `apply(M, F, A)` raised `badarg` because the snapshot
  was stale. `drain_spawn_intents` had the parallel bug (couldn't
  resolve a same-slot-loaded module's spawn intent and killed the
  child with `noproc`). Both now fall back to / mirror the
  CodeServer's `lookup_current`.
- `erlang:apply/3` with a non-existent `M:F/A` raised `badarg` instead
  of OTP's `undef`; both call and tail-call fallbacks now raise undef.

**Iteration 6 (next):** with the architectural fixes in place, the
probe now reports a typed `BootExecError::KernelProcess` with reason
`{error, undef}` from `logger_server:start_link/0`. The dispatch
trace already named the culprit: `ets:whereis/1` inside
`logger_config:new/1` (`lib/kernel/src/logger_config.erl:49`), already
flagged P2 MISSING in the Phase 2 survey
(`docs/process/phase2-bif-survey.md:586`). Wire `ets:whereis/1`, then
re-run; the empirical loop continues until the probe's
`is_running("kernel")` assertion goes green.

## Soon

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
