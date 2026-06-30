# Cold-start -- kernel boot-to-ready latency

- **Lever**: reduce `kernel_boot_to_ready` (daemon, no app), currently straddling
  the <100ms bar.
- **Branch**: `perf/cold-start`
- **Status**: on-the-bar (straddling); narrowing experiment.

## Current state

Measured **~80-122ms** depending on host load (quiesced clears ~80-94ms; loaded
misses ~110-122ms, `status.md` "Cold start, Class-4"). Bare VM init
(`scheduler_init`) is **~0.3ms** -- so essentially ALL the cost is OTP kernel
boot bytecode on the switch interpreter (the dispatch cliff applied to boot, not
a separate gap). Boot path: `BootExecutor::run`
(`dreamvm-sched/src/controllers/boot_executor.rs:346`) drives
`no_dot_erlang.boot` -- ~21 directives: `primLoad`/`ensure_loaded` per
kernel+stdlib module, then `kernelProcess(application_controller,...)`, logger,
`application:ensure_all_started(kernel)`. Rig: `scripts/perf-cold-start.sh` ->
`crates/dreamvm/benches/cold_start.rs`. (The embedded-OTP zip re-parse that made
embedded boot ~12s is already fixed; embedded ~= disk ~0.7s wall.)

## Hypothesis

Dispatch-bound boot bytecode, so [[jit-tier2]] + the already-landed narrow-`Term`
help proportionally. But there are **boot-specific** levers the runtime levers
don't touch:
1. **Lazy / deferred module load** -- `primLoad` ensures-loaded each module up
   front; modules not on the ready critical-path could load on first call. Risk:
   BEAM-compat -- boot order is load-bearing.
2. **Boot-state snapshot / AOT prebake** -- snapshot the post-`ensure_all_started
   (kernel)` scheduler state once, restore it, skip re-executing deterministic
   boot bytecode each cold start. The contingent work the bench header
   (`cold_start.rs:16-18`) explicitly gates on this number. Highest payoff,
   highest complexity; design-doc first.
3. **Pre-resolved boot-module IR cache** -- the kernel/stdlib `.beam` set is
   fixed + bundled (embedded-otp); cache the lowered IR so each cold start skips
   loader+lowering. Cheaper than (2), narrower.

## Sub-chunks

- **(S)** attribution: instrument `BootExecutor` to time per-directive
  (`primLoad` vs `kernelProcess` vs `apply`) -- know the load/lower share vs the
  init-bytecode share before choosing a lever.
- **(M)** pre-lowered boot-module IR cache (lever 3); criterion `kernel_boot_to_ready`.
- **(M)** lazy `primLoad` for non-critical-path modules (lever 1); differential
  vs OTP boot order + the `phase3_otp_ac_kernelprocess_boot` test.
- **(XL, DEFERRED, design-doc)** boot-state snapshot/restore (lever 2).

## Attribution target

`scripts/perf-cold-start.sh` (`kernel_boot_to_ready` headline; `scheduler_init`
floor). Per-directive timing added in the attribution chunk.

## Gleam multi-invocation amplification

`gleam build`/`gleam run` spawns **20+ concurrent** `erl -noshell -boot
no_dot_erlang -eval ...` toolchain-discovery probes per invocation, each paying
the FULL boot (~1.2s DREAM vs ~0.1s OTP, ~10x -- `Gleam DIV-2`). A marginal
per-boot win is multiplied 20x in the Gleam path -- cold-start is the single
highest-leverage latency lever for the Gleam/escript/mix noshell story. Same
boot-script-on-switch-interpreter cost, not a Gleam bug.

## Risks

BEAM-compat on boot order (lazy-load + snapshot both touch observable boot
semantics -- differential-gate hard). Host-noise dominates the straddle; the
release-gate number needs a quiesced host.

## Dependencies / sequencing

[[dispatch-levers]] + [[jit-tier2]] (shared dispatch residual), narrow-`Term`
(landed), the embedded-OTP bundle (fixed boot module set enables the IR cache).

## Safe/unsafe

Safe stable Rust. Snapshot/restore (XL) may want careful `unsafe` for state
serialization -- defer that to its design doc under ADR 0009 if it materializes.
