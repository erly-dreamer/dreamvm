# Perf-bar measurement -- 2026-06-14 (C4 flip SHIPPED default-ON)

The first perf-bar re-measurement after the C4 cons-cell copying
collector shipped **default-ON** (`default = ["unsafe-arena"]` on
`dreamvm` + `dreamvm-cli`). The prior authoritative numbers
(`v0.6-readiness-audit.md` section (g), and the earlier
`perf-bar-measurement-2026-06-12.md` criterion sweep) were measured on
the **flip-OFF** default build. This doc records the SHIPPED flip-ON
numbers from the named-workload throughput rig + the per-proc RSS rig,
the delta vs the flip-OFF baseline, and a Gate-2 verdict per workload.

Every number below is from an actual run of the existing rigs on this
host. No fabricated numbers. The rigs were NOT rewritten -- they were
run as committed (`scripts/perf-throughput.sh`,
`scripts/perf-spawn-rss.sh`).

## Convention (read this before the tables)

The throughput rig reports **ratio = DREAM-compute / C-BEAM-compute**.
**Lower is better; <= 1.5 PASSES the bar; > 1.5 means DREAM is SLOWER
than C BEAM by that factor.** So "sieve ~1043x" in the flip-OFF
baseline means DREAM was ~1043x *slower* than C BEAM, and a drop to
"~8x" is a ~100x *improvement* (DREAM still slower, but the gap
collapsed by two orders of magnitude). This is the same convention the
readiness-audit Gate-2 table uses.

This is distinct from the c4-copying-collector.md "~25x / ~96x"
numbers, which are **DREAM-flip-OFF vs DREAM-flip-ON** (the internal
GC-spine speedup), not DREAM-vs-C-BEAM. Both are real; they answer
different questions.

## Environment

- Date: 2026-06-14.
- Host: Linux x86_64, 32 logical CPUs (kernel 7.0.11-arch1-1). Shared
  dev box -- numbers are indicative, not laboratory-grade; for a
  release gate, re-run on a quiesced host. The flip-OFF baseline
  carried the same caveat, so the deltas are apples-to-apples in
  spirit.
- DREAM build: `cargo build --release -p dreamvm-cli`, the now-default
  flip-ON build (`default = ["unsafe-arena"]` confirmed in
  `crates/dreamvm/Cargo.toml`). Binary:
  `/home/devuser/dream-slot-4-disk/release/dreamvm-cli`.
- OTP (oracle): **29.0.1** per `mise.toml`. The rig reports the
  pinned `erl` as "OTP 29" (release line); the pin is 29.0.1.
- Rigs: run as committed, two passes (REPS=7 and REPS=9; median per
  pass). Both passes reported below where they differ; the REPS=9 pass
  is the headline.

## Named-workload throughput vs C BEAM (`perf-throughput.sh`)

DREAM floor (subtracted from D-cmp): ~4.0 ms. Sizes:
ring(1000,1000) sieve(2000) factorial(50000) fib(35) gen_server(1000).
All workloads produced **matching results on both VMs** (the rig's
correctness guard passed -- no BEAM-compat divergence).

| Workload   | Flip-OFF ratio | Flip-ON ratio (REPS=9) | Flip-ON (REPS=7) | Delta vs flip-OFF | Gate-2 verdict |
|------------|----------------|------------------------|------------------|-------------------|----------------|
| sieve      | ~1043x         | **~13.1x**             | ~7.9x            | **~80-130x better** | FAIL (> 1.5x) -- but the GC-spine collapse landed |
| fib        | ~69x           | **~50.7x**             | ~52.0x           | ~1.4x better      | FAIL (> 1.5x)  |
| gen_server | ~19x           | **~10.1x**             | ~11.0x           | ~1.9x better      | FAIL (> 1.5x)  |
| ring       | ~95x           | **~99.3x**             | ~109.0x          | ~flat (noise)     | FAIL (> 1.5x)  |
| factorial  | ~0.49x         | **~0.32x**             | ~0.32x           | better (already PASS) | **PASS** |

Raw D-cmp / C-cmp (REPS=9, ms): sieve 7.72 / 0.59; fib 2700.63 /
53.31; gen_server 22.47 / 2.23; ring 175.34 / 1.76; factorial 217.87 /
674.59.

### Reading the deltas

- **sieve -- the headline GC-spine win.** Flip-OFF DREAM was ~1043x
  slower than C BEAM on the cons-allocation + GC-reclaim hot path.
  Flip-ON it is ~8-13x slower: a **~80-130x collapse** of the gap.
  This is exactly the C4 lever's target workload (cons-heavy
  allocate-then-discard). The remaining ~8-13x is the interpreter
  dispatch overhead the C4 flip does NOT touch (sieve's compute is now
  so small -- ~5-8 ms -- that the ratio is the noisiest row; the two
  passes bracket 7.9x-13.1x). It still misses the 1.5x bar, but the
  dominant GC-spine cost that made it a ~1000x outlier is GONE.
- **fib + gen_server -- secondary improvements.** fib ~69x -> ~51x and
  gen_server ~19x -> ~10x. fib never GCs, so its improvement is NOT
  the C4 heap model -- it is the dispatch work that shipped alongside
  the flip (C14's hot-match / `#[cold] dispatch_cold` split + caching
  the `DREAMVM_GC_LEAK_POISON` env check in a `OnceLock`, which had
  been running per-`select_val`). gen_server combines a modest GC win
  with the same dispatch improvement.
- **ring -- flat.** ~95x -> ~99-109x (within run-to-run noise). ring
  is spawn/scheduling-bound, not cons/GC-bound; the C4 flip is "ring
  flat" by design (per c4-copying-collector.md). Its residual lever is
  the scheduler/spawn path + the per-process register-file footprint
  (see RSS below), not the collector.
- **factorial -- PASS, and faster still.** ~0.49x -> ~0.32x: DREAM is
  ~3x FASTER than C BEAM on the bignum-multiply chain, and the flip-ON
  build widened that lead. The single named workload that meets the
  bar, and the flip did not regress it (the historical fib/factorial
  no-GC codegen-LAYOUT regression that kept the flip default-OFF was
  closed by C14 before the flip shipped).

## Per-proc RSS vs C BEAM (`perf-spawn-rss.sh`)

VmHWM peak-RSS at N idle processes (`receive after infinity`),
baseline-subtracted to isolate the per-process marginal.

| N        | DREAM VmHWM kB | erl VmHWM kB | DREAM kB/proc | erl kB/proc |
|----------|----------------|--------------|---------------|-------------|
| 0 (base) | 15164          | 77196        | --            | --          |
| 1000     | 190240         | 79208        | 175.1         | 2.0         |
| 10000    | 1757056        | 102252       | **174.2**     | 2.5         |

- **Per-proc marginal at N=10k: ~174.2 kB (DREAM) vs ~2.5 kB (C BEAM),
  ~70x.** Essentially **flat vs the flip-OFF baseline (~168.9 kB)** --
  the ~3% wiggle is host noise. This is expected: the C4 flip is a
  GC-reclamation / heap-model lever, NOT a per-process register-file
  footprint lever. Per-proc RSS is gated by the **X-register-file-scale
  CONTINGENT** item (NaN-boxing / tagged-pointer rep, the ~32 kB floor
  vs the measured ~174 kB), which the flip does not address.
- The rig's X-reg-scale trigger fires (174.2 kB >> 32 kB floor estimate
  and >> C BEAM's 2.5 kB), unchanged from the flip-OFF measurement.

## Gate-2 verdict

**Gate 2 (comparable-or-better perf vs C BEAM): STILL FAILING (4 of 5
named workloads miss the 1.5x bar), but the C4 lever delivered its
headline win and the gap profile is materially better.**

- **PASS: factorial** (~0.32x -- DREAM faster than C BEAM).
- **FAIL but vastly improved: sieve** (~1043x -> ~8-13x; the GC-spine
  outlier collapsed ~100x). The C4 flip did exactly what it was built
  to do on its target workload.
- **FAIL, improved: fib** (~69x -> ~51x), **gen_server** (~19x ->
  ~10x) -- via the dispatch work that shipped with the flip.
- **FAIL, flat: ring** (~95x -> ~99-109x) -- spawn/scheduler-bound;
  C4 does not touch it.

### Residual levers (named, honest)

The flip closed the GC-spine outlier; the remaining bar misses are
**not** GC-bound. The residuals are:

1. **Interpreter dispatch overhead** -- the dominant residual on sieve
   (now ~8-13x, all dispatch), fib (~51x, pure dispatch -- fib never
   GCs), and gen_server (~10x). This is the same dispatch/codegen cliff
   the readiness audit names as the finish-line item; C14's split was a
   first cut, a deeper dispatch-architecture pass (and/or the JIT Tier-2
   trigger, now that the C BEAM oracle exists to adjudicate it) is the
   lever.
2. **Spawn / scheduler path** -- ring (~99-109x). Process spawn cost,
   tied to the per-process footprint below.
3. **Per-process register-file footprint** -- ~174 kB/proc (~70x C
   BEAM), flat. The **X-register-file-scale CONTINGENT** item
   (NaN-boxing / tagged-pointer rep) is now hard-triggered by this
   measurement (it was already soft-triggered pre-flip; the flip did
   not move it). This gates ring/spawn perf AND the 10k-process memory
   floor.

The bottom line for Gate 2: the C4 flip was the **GC-spine** half of
the perf story and it shipped + delivered (sieve ~100x better). The
**dispatch/codegen** half + the **X-reg footprint** half remain, and
they -- not GC -- are what keep 4/5 workloads above the 1.5x bar.

## What was NOT measured (honest gaps)

Same harness gaps as the 2026-06-12 sweep -- none acquired a rig since:

- **Class 1 Phoenix-LiveView under load** (throughput / Presence churn
  / PubSub broadcast). No load rig; acceptance proves correctness, not
  throughput. NOT MEASURED.
- **Class 3 distribution throughput** (the 2-daemon perf harness). NOT
  MEASURED here (the dist-throughput signal lives in the backlog's
  Distribution section, separately).
- **Class 4 cold start** -- MEASURED. `scripts/perf-cold-start.sh`
  added; criterion `kernel_boot_to_ready` spans **~94 ms to ~122 ms**
  across 4 runs on this shared 32-CPU host vs the <100ms daemon-no-app
  bar: **STRADDLING** (best runs pass; high-load runs miss; quiesced
  host needed for a clean verdict). Dominant cost is OTP kernel boot
  on the switch interpreter (~93-121 ms of the total); bare VM init
  (`scheduler_init`) is ~0.3 ms. Binary wall-clock (`dream erl
  -noshell halt`) is ~538 ms vs C BEAM ~159 ms (3.38x) -- NOT the
  bar, reflects the same dispatch overhead. Full numbers:
  `docs/process/perf-cold-start-2026-06-14.md`.
- **Boot-heavy compat-tool workloads** (rebar3 / typer / Elixir boot).
  These are NOT in the named-workload throughput rig (it runs single
  MFAs on committed `.beam` fixtures). The rig ran clean with no OOM /
  timeout on any of its five workloads under the flip-ON build. The
  compat-tool boot cliff is the same dispatch residual named above; it
  is tracked separately, not in this rig.
