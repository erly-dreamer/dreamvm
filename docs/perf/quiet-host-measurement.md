# Quiet-host performance measurement

Use this procedure for current runtime measurements. The commands below it
preserve the historical v0.7 campaign; their feature choices, runtime policies,
and recorded OTP version do not describe the current product.

## Current procedure

1. Freeze the source, ordinary release executables, features, toolchain, input,
   and exact command before measuring. Use the mise-pinned OTP for the current
   oracle. Keep diagnostic instrumentation separate from timed executables.
2. Ask active agents to pause builds, tests, and other CPU work. Wait for their
   acknowledgement and check for remaining Cargo, rustc, nextest, and workload
   processes. A load-contended execution is a smoke check, not timing evidence.
3. Inspect the host's CPU topology and governor. Pin both sides to the same
   verified core set. A powersave governor is valid when held constant across
   both products; affinity alone does not make a busy host quiet.
4. Verify identical expected output, then use existing rigs. For frozen commands,
   `scripts/perf-fixed-compare.py` records an A/A noise control and interleaved
   A/B samples, task CPU, hardware counters, and optional peak RSS. Keep useful
   raw samples in a working directory outside the repository and report
   uncertainty rather than selecting a favorable run.
   If contention or variance obscures the decision, inspect host load and take
   more paired samples under comparable conditions. Stop when the evidence
   supports a win, loss or practical tie; do not keep sampling for a preferred
   verdict. More samples cannot repair systematically unmatched conditions.
5. Distinguish whole-command startup and CPU from in-VM work, throughput, tails,
   and footprint. Instructions help explain executed work; they do not measure
   bytes copied or shared-ownership contention. Choose additional observations
   for the suspected cost and report counter scope accurately.
6. Record the settings, workload, provenance and results concisely in [dated
   runs](runs/README.md).
   Update [performance status](status.md) when the result changes qualified
   standing. Commit only sanitized Markdown findings, replay commands, relevant
   settings, and small useful tables. Check for host paths, identifiers, and
   incidental environment details. Do not commit raw or compressed JSON/JSONL,
   logs, profiles, or host inventories. Resume agents as soon as measurement ends.

A narrow improvement does not close an original benchmark row on a different
input or establish full-runtime recovery. The
[performance plan](../plans/otp-performance-gap-closure.md) defines that boundary.
Use matched products on the same host; historical absolute counter values from
another host are not direct controls.

## Historical v0.7 campaign

The remaining recipes retain the original campaign's workload rationale and
commands. Consult the current runtime and dated evidence before reusing a
feature flag, scheduler policy, or expected performance shape.

## Part A: JIT call-path A/B (criterion: JIT-on vs interpreter)

Isolates the three v0.7 dispatch-cliff levers in one binary, each run through the
pure interpreter and then the Cranelift leaf-JIT (see
`crates/dreamvm/benches/jit_call_paths.rs` for the workload rationale):

| group           | workload                          | lever                          |
|-----------------|-----------------------------------|--------------------------------|
| `jit_recursion` | `fib/1` self + `rec_mutual:ev/1`  | S3a inline + S3d native recursion |
| `jit_tailchain` | `jit_tailchain:run/1`             | S3e general (non-self) tail-call |
| `jit_callext`   | `jit_callext_a:run/2`             | S7 cross-module CallExt          |

**The A/B needs `--features unsafe-jit`**: a default build compiles the bench
but the `/jit` legs re-run the interpreter (the factory-registration line is
`#[cfg]`-compiled-out), so the ratio is ~1x and meaningless. Run:

```bash
# Build the quiet-box target once (isolated target-dir per worktree).
cargo bench -p dreamvm --features unsafe-jit --bench jit_call_paths -- --save-baseline v07
```

Read the ratio per size directly from criterion's output: for each id the
`/interp` and `/jit` groups are printed side by side, e.g.
`jit_recursion/interp/fib/fib_n32` vs `jit_recursion/jit/fib/fib_n32`. The
JIT/interp ratio is `jit_time / interp_time` (lower = bigger JIT win).

Expected shape (from the landed increments; CONFIRM on the quiet box, do not
copy these as measurements):

- `jit_recursion/fib`: a real JIT win (Shape-1 native self-recursion;
  `experiments/jit-recursion-deopt.md` reports ~2.5x on `fib(32)`).
- `jit_recursion/mutual_ev`: a real JIT win (SCC native recursion, increment 2).
- `jit_tailchain`: expect a win if S3e general tail-call compiles the chain; a
  wash means the chain is still interpreter-only (record which).
- `jit_callext`: expect ~FLAT today: cross-module CallExt stays on DEOPT until
  the code-reload invalidation substrate lands (`docs/crates/dreamvm-jit-cranelift.md`).
  This row is the S7 baseline; it turns into a win when S7 lands, no bench change.

Optional cross-check against the standalone JIT benches (per-op slope, live seam):
`cargo bench -p dreamvm-jit-cranelift --features unsafe-jit`.

---

## Part B: DREAM-vs-OTP compute ratios (`scripts/perf-throughput.sh`)

The wall-clock oracle: same `.beam` fixture + same MFA on DREAM and the
mise-pinned OTP 29.0.1 `erl`, startup-subtracted, ratio = DREAM / C-BEAM (lower
is better). The v0.7 JIT levers now have rows here (`mutual` / `tailchain` /
`callext`) alongside the existing `fib` / `sieve` / `gen_server` / `factorial` /
`ring`.

```bash
# Measure the current default build. Legacy generated execution is disabled.
REPS=11 scripts/perf-throughput.sh

# For an explicit embedded-bundle build without other default features:
cargo build --release -p dreamvm-cli \
  --no-default-features --features embedded-otp,embedded-elixir
DREAM_BIN=<that-binary> REPS=11 scripts/perf-throughput.sh
```

The script prints a `ratio` column per workload and a correctness guard (DREAM
result must equal `erl`'s: a mismatch is a loud FAIL, more valuable than a perf
number). Copy the `mutual` / `tailchain` / `callext` ratios into the
compute-microbench table in `status.md` next to `fib`/`sieve`.

**PGO variant (another ~11-22%, `experiments/pgo-release-build.md`):**
`just release-pgo` then point `DREAM_BIN` at the PGO'd binary.

---

## Part C: historical R6 serving +S4 steal-on scale-out gate

**Historical record.** This section preserves measurements from the retired
process-migration implementation. A later exact-work counter run exposed a
severe regression: the steal-on path fell from about 1,950 requests/second with
stealing off to 485 at +S2 and 118 at +S4. The runtime now uses fixed scheduler
residency and no longer recognizes `DREAM_SERVING_STEAL`. The current acceptance
gate checks pinned multi-owner saturation and delivery correctness without a
resident-home witness. See
`runs/phoenix-fixed-work-scheduler-observer-2026-08-02.md`.

The historical gate passed after repairing a spurious `noproc` DOWN for a live
migrated `{alias,demonitor}`
monitor target (monitor routing trusted the pure `id%N` resolver over the inbox
directory; see the
[root-cause note](experiments/serving-multisched-stall.md#root-cause)); fixed by
directory-authoritative monitor routing. The current
`crates/dreamvm-acceptance/tests/serving_saturation_pinned.rs` retains the
nonmovement liveness and misroute coverage. Historical measured scale-out was
+S1 1584 -> +S4 7562
(4.77x) -> +S8 11214 -> +S16 13407 rt/s; 0 errors at +S{1,4,8}; +S16 showed 1 error
in 69k. The steps below reproduce the workload shape only; they do not re-enable
the deleted movement authority.

**Governor on this box:** `scaling_governor` is `powersave` and cannot be set to
`performance` (no root), and always has been, so every measurement here is on the
same governor. The DREAM/C-BEAM ratios are directly comparable (both sides, same
governor); the scale-out SHAPE (+S4/+S1) is also governor-consistent. These are real
comparative numbers, not a throwaway smoke.

The former steal toggle and migration-count wind-down line no longer exist.

**Run the saturation curve** (the rig that first exposed the stall):

```bash
SCHEDULERS=4 MODE=saturation CLIENTS=32 DURATION_MS=5000 \
  scripts/perf-phoenix-liveview-load.sh
```

**What the historical migration gate required:**

1. **Nonzero rt/s** at +S4, and ABOVE the S1 dispatch floor (~1750-1900 rt/s).
   Steal-ON scale-out is only proven if +S4 > +S1; a flat curve at the floor
   means migration is not helping (or is being avoided).
2. **0 errors**: the phase histogram (`connect:` / `join-send:` / `join-reply:`
   / `pong-read:`) must be empty. Any `pong-read` stall = the delivery-misroute
   regression is back.
3. **Siblings actually migrate**: while the load runs, the sibling scheduler
   threads must show work migration (not idle `S`-state the whole run). Confirm a
   handler actually moved schedulers; a run where nothing migrates proves nothing
   about the seam.
4. **Layout-shake**: rebuild with a trivial perturbation (add a dummy function)
   and re-run N>=4. The stall was near-deterministic PER BINARY but layout-modulated
   between ~2% and ~100% per-client trip probability, so a single lucky binary can
   masquerade as a fix. Green must hold across the shake.

**Curve across schedulers** (the scale-out evidence, not just correctness):

```bash
for S in 1 4 8 16; do
  SCHEDULERS=$S MODE=saturation CLIENTS=32 DURATION_MS=5000 \
    scripts/perf-phoenix-liveview-load.sh
done
```

Record the rt/s at each +S for historical comparison. Under the current pinned
fallback, this curve measures fixed-owner dispatch and multi-owner runtime
saturation. It neither proves a particular request crossed homes nor authorizes
re-enabling movement. A flat curve is not by itself a routing failure.

**Arena-UAF completeness slice (run alongside, the periodic arc-A check):** the
serving + ETS + monitor/profile ASan matrix: see
[Off-heap ownership findings](experiments/serving-multisched-stall.md#off-heap-ownership-findings)
and `rigs/trace_config_uaf.escript`. The cross-node dist ASan slice remains
cluster-gated.

---

## Where results land

- **`status.md` `## Compute microbenches` table:** the Part B DREAM-vs-OTP
  ratios (add `mutual` / `tailchain` / `callext` rows), plus a note on the Part A
  JIT-vs-interp deltas per lever.
- **`status.md` serving section + `experiments/serving-multisched-stall.md`:**
  the Part C +S curve and its explicitly historical movement result.
- **`runs/<name>-<date>.md`:** a concise sanitized summary when a maintained
  claim needs more explanation. Keep useful raw output outside the repository;
  a result does not need permanent raw receipts.

Nothing here is committed with numbers baked into the harness: the harness is
deterministic and re-runnable; the numbers are dated evidence in `status.md` /
`runs/`.
