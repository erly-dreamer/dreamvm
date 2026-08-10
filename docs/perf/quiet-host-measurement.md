# Quiet-host measurement runbook: the v0.7 perf-parity batch

> Companion (2026-07-10): for measurements that CANNOT wait for a quiet
> host, `scripts/perf-counters.sh` reports hardware-counter ratios that
> tolerate load (`instructions:u` is deterministic to ~0.02% under
> load). Cross-VM counter rules (OTP pinning + per-VM boot subtraction)
> are in `ideal/README.md`; wall-clock verdicts still follow THIS doc.


The **turnkey** command list for the deferred v0.7 perf measurements. The dev
box runs concurrent agents (load) and cannot produce trustworthy numbers; this
doc exists so that when a quiet box is free the measurement is copy-paste, and
the results land in one known place (`status.md`).

**Golden rules:**

1. **A quiet box, or it does not count.** No other agents, no builds in flight.
   A load-contended run is a SMOKE (proves the harness runs), never a measurement.
   **Governor:** this box is `powersave`-locked (no root to set `performance`) and
   ALWAYS has been: so every measurement, past and present, is on the same governor.
   The v0.7 metric is the **DREAM / C-BEAM ratio**, which is governor-consistent (both
   sides run under the same governor on the same box); the ratios are directly comparable
   across measurements. Only absolute wall-clock is not at performance-governor peak, and
   that is a constant, not a confound. Do NOT discard powersave numbers as "not real":
   the ratio is the real comparative signal.
2. **Record numbers in `docs/perf/status.md`**: the compute-microbench table
   (`## Compute microbenches`) for the DREAM-vs-OTP ratios, and the JIT-vs-interp
   deltas alongside. `status.md` is EVIDENCE only; the levers/analysis live in the
   owner crate docs and `experiments/`.
3. **Commit numbers in their own commit**, separate from harness code, so a
   re-measure is a clean diff. The harness (this doc, the benches, the rig rows)
   is committed WITHOUT numbers.
4. **Hybrid CPUs (separate P/E-core PMUs) change the counter rules.** On a
   hybrid host, `perf stat` reports one row per PMU (`cpu_core/instructions/u`
   and `cpu_atom/instructions/u`); the perf scripts sum the numeric rows, which
   keeps `instructions:u` scheduling-independent. Cycles and wall time are NOT
   core-type-independent: an unpinned workload may land on either core class
   per run, so for a cycle or wall verdict pin both sides to one core class
   (for example `taskset -c 0-7` for the P-cores) and say so in the run record.
   The maintained cold-start commands use CPUs 0-7 because that is the
   homogeneous performance-core set on the current measurement host. Inspect
   `lscpu -e` and substitute a verified homogeneous set elsewhere; CPU affinity
   does not turn a host with competing work into a quiet host. The cold-start
   policy comparison deliberately observes a warm page cache and must not be
   described as first-access latency or a cache-eviction experiment.
   Counter baselines from different hosts are never directly comparable;
   re-measure both sides of a ratio on the same host and core class.
5. **`instructions:u` is blind to a copy-bound defect.** A wide `memcpy` moves
   many bytes per retired instruction, so a change that removes bulk copying
   barely moves the instruction count even when it removes most of the run
   time. Removing two whole-accumulator copies per binary append cut wall time
   at 131072 appends from 6391 ms to 63 ms while `instructions:u` fell only
   2.0x; `cache-references:u` over the same pair fell from 2.3e9 above baseline
   to nothing measurable, which is the observation that actually matched the
   change. When the suspected work is data movement rather than executed logic,
   state a memory-traffic counter as the work observation and keep
   `instructions:u` as the corroborating row.

The harness has three parts. A + B feed the compute-microbench table; C is the
R6 serving scale-out gate.

---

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
# Measure the DEFAULT (unsafe-jit is default-ON in the shipped binary, ADR 0024).
REPS=11 scripts/perf-throughput.sh

# For the JIT-vs-no-JIT contribution, also measure the opt-out build:
cargo build --release -p dreamvm-cli \
  --no-default-features --features unsafe-arena,embedded-otp,embedded-elixir
DREAM_BIN=<that-binary> REPS=11 scripts/perf-throughput.sh
```

The script prints a `ratio` column per workload and a correctness guard (DREAM
result must equal `erl`'s: a mismatch is a loud FAIL, more valuable than a perf
number). Copy the `mutual` / `tailchain` / `callext` ratios into the
compute-microbench table in `status.md` next to `fib`/`sieve`.

**PGO variant (another ~11-22%, `experiments/pgo-release-build.md`):**
`just release-pgo` then point `DREAM_BIN` at the PGO'd binary.

---

## Part C: R6 serving +S4 steal-on scale-out gate (PASSED + FLIPPED, 2026-07-05)

**CURRENT POLICY (2026-08-02).** This section records the historical decision
and its evidence. A later exact-work counter run exposed a severe regression:
the current steal-on path falls from about 1,950 requests/second with stealing
off to 485 at +S2 and 118 at +S4. The stock serving daemon therefore defaults
stealing off again. `DREAM_SERVING_STEAL=on` continues to exercise this
correctness gate while the idle-probe and cross-home ownership policy is
redesigned. See
`runs/phoenix-fixed-work-scheduler-observer-2026-08-02.md`.

**DONE.** The gate passed and `serving_steal_enabled()` now defaults ON. The last
correctness bug was a spurious `noproc` DOWN for a live migrated `{alias,demonitor}`
monitor target (monitor routing trusted the pure `id%N` resolver over the inbox
directory; see the
[root-cause note](experiments/serving-multisched-stall.md#root-cause)); fixed by
directory-authoritative monitor routing. `crates/dreamvm-acceptance/tests/serving_saturation_steal_on.rs`
is un-`#[ignore]`d and is now a permanent regression guard (5/5 deterministic).
Measured scale-out (steal-on default, powersave-locked box): +S1 1584 -> +S4 7562
(4.77x) -> +S8 11214 -> +S16 13407 rt/s; 0 errors at +S{1,4,8}; +S16 showed 1 error
in 69k: a +S16 gate run is owed (the gate validates +S4). The steps below remain the
runbook for RE-measuring the +S curve or re-running the gate.

**Governor on this box:** `scaling_governor` is `powersave` and cannot be set to
`performance` (no root), and always has been, so every measurement here is on the
same governor. The DREAM/C-BEAM ratios are directly comparable (both sides, same
governor); the scale-out SHAPE (+S4/+S1) is also governor-consistent. These are real
comparative numbers, not a throwaway smoke.

**The flip is now the default:** serving is steal-ON by default; set
`DREAM_SERVING_STEAL=off` for the pre-flip steal-off behaviour (diagnostics/repro).
A migration-count wind-down line is emitted at teardown under steal-on for gate (c).

```bash
DREAM_SERVING_STEAL=on ... scripts/perf-phoenix-liveview-load.sh   # steal-ON serving
```

**Run the saturation curve** (the rig that first exposed the stall):

```bash
SCHEDULERS=4 MODE=saturation CLIENTS=32 DURATION_MS=5000 \
  scripts/perf-phoenix-liveview-load.sh
```

**What GREEN looks like (all four required):**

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

Record the rt/s at each +S. The re-enable checklist item (c) passes when +S4
saturation is nonzero rt/s, 0 errors, siblings migrate, and holds across the
layout-shake. Then (d): the +S serving curve joins the scheduler-touching
validation set, and the serve-loop `disable_steal()` can be dropped ON MAIN.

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
  the Part C +S curve rt/s and the green/not-green verdict on the steal-ON flip.
- **`runs/<name>-<date>.md`:** the full verbatim run artifact if a deeper
  snapshot is warranted (the `runs/` convention, e.g. `app-latency-2026-06-30.md`).

Nothing here is committed with numbers baked into the harness: the harness is
deterministic and re-runnable; the numbers are dated evidence in `status.md` /
`runs/`.
