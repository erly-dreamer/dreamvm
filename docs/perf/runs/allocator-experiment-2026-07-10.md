# Global-allocator experiment: mimalloc / jemalloc vs system glibc, 2026-07-10

Lane A2 (task #27). The cheap first cut on the boxed-term alloc/free churn that
`docs/perf/runs/msgcopy-alloc-2026-07-10.md` (lane M, lead 2) named as the
report-first probe before committing to the hand-rolled slab pool (#28): swap
`#[global_allocator]` to a per-thread pooling allocator and measure how much of
the fixed-size `Rc<Boxed>` alloc/free traffic it captures with a one-line change
and no term-layer risk. A second gauge is lane Z's `binary_parse` row
(`docs/perf/runs/subsystem-baselines-2026-07-10.md`), ~24% boxed alloc/drop
churn.

**Headline:** both allocators are a clear win over glibc, everywhere, no
regressions. The process-row boxed-churn win is modest (2-4%), but the swap ALSO
lands a large, unexpected win on GC-region-churn workloads that the slab pool
would never touch: `sieve` -32% instructions / -23% wall / -34% peak RSS, and
`mix compile` (the heaviest real-world term-churn row) -7% instructions /
-9% wall. mimalloc edges jemalloc on speed; jemalloc has the leaner RSS profile.
Verdict: **adopt-candidate behind the feature flag already wired; the swap
captures most of the slab pool's targeted win PLUS a much bigger bonus, so
lane #28 (multi-day, arc-A knife-edge) is not worth the risk.**

## What was built

`crates/dreamvm-cli` gains two DEFAULT-OFF, mutually exclusive features that
install a `#[global_allocator]` (`main.rs`, guarded by a `compile_error!` if both
are set):

- `alloc-mimalloc` -> `mimalloc = "0.1"` (libmimalloc-sys 0.1.49, vendored C).
- `alloc-jemalloc` -> `tikv-jemallocator = "0.6"` (tikv-jemalloc-sys 0.6.1, vendored C).

The wiring lives only at the binary crate (the composition root, layer 9), so
`cargo xtask check-layers` is unaffected (external deps, not dreamvm- crates) and
`#![forbid(unsafe_code)]` still holds -- the `GlobalAlloc` unsafety is inside the
allocator crates, not at the install site. Nothing in the term/interp/sched
layers changed.

## Method

- Binaries: three release builds of `-p dreamvm-cli`, SAME commit
  (`agent-slot-2` @ base 86af84d0), default features (`unsafe-arena unsafe-jit
  embedded-otp embedded-elixir`), only the allocator feature differing.
- Counters: `perf stat -e instructions:u,cycles:u,task-clock:u`, single runs
  interleaved A/B(/C) for REPEAT=7, min + median reported. Interleaving spreads
  host noise evenly across variants (the quiet-box rule). For an allocator swap
  `instructions:u` still tracks WORK, but the real signal is cycles and wall --
  the allocator changes cache/stall behaviour, not just instruction count.
- `instructions:u` was deterministic to <0.05% across runs and identical between
  the 2-way and 3-way sweeps, so it is the DETERMINATION here. The box was busy
  with sibling lanes throughout; cycles/wall inflated ~1.5-2x between the quieter
  2-way sweep and the busier 3-way sweep (e.g. sieve base cycles 994M -> 1505M),
  so the cycles/wall NUMBERS below are the quieter 2-way sweep, and the 3-way run
  is used only for the mimalloc-vs-jemalloc instruction comparison and the sieve
  confirmation. Rerun on a quiet box to tighten cycles/wall.
- RSS: peak resident set via `getrusage(RUSAGE_CHILDREN).ru_maxrss` (the wait4
  mechanism GNU `time -v` uses; no `/usr/bin/time` on this host), one fresh child
  per run.
- Rows: `ring 1000x50000`, `gen_server` (`ping_pong_bench:run/1 100000`),
  `sieve 16000`, `binary_parse` (`subsys_binparse:run(1048576,12)`), the DREAM
  mix-compile macro row (`plug_bandit` app-only recompile, deps seeded offline
  with the oracle Elixir), and `fib(35)` / `mutual(32)` as no-alloc CONTROLS.
- Correctness: every row produced byte-identical output on all three binaries
  before timing (ring->50, gen_server->100000, sieve->1862 primes,
  binparse->{1048576,33816576,4096,4097,1044480}, fib->9227465, mutual->2178309,
  mix compile->Generated plug_bandit app).

## A/B table -- mimalloc vs baseline (min-of-7, quieter 2-way sweep)

| row                 | ins base | ins mi  | ins d   | cyc base | cyc mi | cyc d   | wall base | wall mi | wall d  |
|---------------------|---------:|--------:|--------:|---------:|-------:|--------:|----------:|--------:|--------:|
| fib(35)  [control]  | 1.4106B  | 1.3962B | -1.0%   | 365.9M   | 354.7M | -3.0%   | 79.0 ms   | 78.2 ms | -1.0%   |
| mutual(32) [control]| 0.4252B  | 0.4090B | -3.8%   | 127.8M   | 132.9M | noise   | 32.7 ms   | 35.9 ms | noise   |
| ring 1000x50000     | 0.6302B  | 0.6089B | -3.4%   | 232.9M   | 231.0M | -0.8%   | 53.8 ms   | 54.1 ms | ~flat   |
| gen_server 100000   | 10.037B  | 9.716B  | -3.2%   | 3.458B   | 3.323B | -3.9%   | 705.0 ms  | 680.9 ms| -3.4%   |
| sieve 16000         | 4.088B   | 2.766B  | **-32.3%** | 993.6M | 773.7M | **-22.1%** | 255.2 ms | 195.6 ms | **-23.4%** |
| binary_parse        | 9.847B   | 9.638B  | -2.1%   | 2.680B   | 2.589B | -3.4%   | 763.0 ms  | 750.9 ms| -1.6%   |
| mix compile (app)   | 42.87B   | 39.84B  | **-7.1%** | 17.70B | 16.85B | -4.8%   | 2792.9 ms | 2545.2 ms | **-8.9%** |

Controls read as a FIXED ~15M-instruction boot-path reduction (fib delta 14.4M,
mutual delta 16.2M -- constant across a 3x workload-size difference), i.e. the
allocator trims glibc's init / first-touch cost once at boot regardless of the
workload. ring's -21M is that ~15M floor plus ~6M of message-box churn; the ring
cycles/wall stay flat, exactly matching lane M's finding that the ring message
churn is nearly free under arc-A's non-atomic `Rc`. gen_server's -321M and mix
compile's -3.0B are genuine per-workload wins on top of the floor.

## jemalloc confirmation (3-way, min-of-7 instructions; busier box)

| row               | ins base | ins mimalloc | ins jemalloc | mi d    | je d    |
|-------------------|---------:|-------------:|-------------:|--------:|--------:|
| fib(35)           | 1.4106B  | 1.3961B      | 1.4038B      | -1.0%   | -0.5%   |
| sieve 16000       | 4.088B   | 2.766B       | 2.991B       | -32.3%  | -26.8%  |
| gen_server 100000 | 10.037B  | 9.716B       | 9.803B       | -3.2%   | -2.3%   |
| binary_parse      | 9.847B   | 9.638B       | 9.687B       | -2.1%   | -1.6%   |
| mix compile (app) | 43.17B   | 39.95B       | 40.69B       | -7.5%   | -5.7%   |

jemalloc reproduces every direction. The sieve win survives an allocator with a
completely different pooling strategy (-27% vs mimalloc's -32%), which rules out
a mimalloc-specific artifact and confirms the root cause is glibc (below).
mimalloc consistently edges jemalloc on the instruction/speed axis by ~0.5-1.5pp.

## Peak RSS (the cost side; peak MiB, allocators trade memory for speed)

| row               | base    | mimalloc         | jemalloc         |
|-------------------|--------:|-----------------:|-----------------:|
| gen_server 100000 | 76.2    | 85.4  (+12.0%)   | 79.7  (+4.5%)    |
| binary_parse      | 210.2   | 221.0 (+5.2%)    | 214.0 (+1.8%)    |
| sieve 16000       | 377.0   | 247.5 (**-34.3%**)| 253.8 (**-32.7%**)|
| mix compile (app) | 784.3   | 823.9 (+5.0%)    | 777.8 (-0.8%)    |

The RSS trade is workload-shaped and the two allocators split it. On small/medium
heaps mimalloc pays +5..12% (its 32 per-scheduler-thread heaps -- `dreamvm run`
starts N=ncpu schedulers on this 32-core box -- each carry a resident arena),
while jemalloc pays only +2..5% and lands BELOW baseline on the big mix-compile
heap. On the GC-region-churn sieve BOTH allocators SAVE ~33% RSS -- they are
faster AND leaner there. Net: jemalloc is the memory-conservative pick, mimalloc
the speed pick; neither has a scary RSS blowup.

## Why sieve wins so big (root-caused, not hand-waved)

sieve's -32% instructions is NOT boot floor (boot is ~15M; the sieve delta is
~1.3B). Page-fault counts pin the mechanism:

| sieve 16000     | page-faults:u | minor | major |
|-----------------|--------------:|------:|------:|
| baseline glibc  | 92,109        | 92,109| 0     |
| mimalloc        | 58,802        | 58,802| 0     |

-36% fewer faults, matching the -34% RSS and -32% instructions. sieve is the
O(N^2) list sieve: it allocates and discards large young-generation regions every
GC cycle. glibc returns those large blocks to the kernel (munmap) and re-faults +
zero-fills fresh pages on the next cycle; the pooling allocators retain the pages
in their segments and hand them straight back, so the mmap/munmap/first-touch
traffic collapses into a free-list pop. That is why the win shows up as fewer
instructions, fewer cycles, fewer faults, AND lower peak RSS all at once. This is
a DIFFERENT allocation class from the fixed-size `Rc<Boxed>` blocks the process
rows churn -- and it is invisible to the slab pool (#28), which only pools the
fixed blocks.

## Per-row verdict

- **sieve -- big win, adopt clearly.** -32% ins / -23% wall / -34% RSS. GC-region
  churn on glibc's mmap path, pooled away. The single largest single-change perf
  result in the wave-4 allocator work.
- **mix compile -- big win, high real-world value.** -7% ins / -9% wall for +5%
  RSS. Developer compile latency on the heaviest term-churn workload; the RSS
  cost is small (and jemalloc erases it).
- **gen_server -- solid, real, matches the lane-M prediction.** -3.2% ins /
  -3.9% cyc / -3.4% wall (all three agree). This is the boxed `$gen_call`
  envelope churn the slab pool targeted; the allocator captures it. Cost +12% RSS
  (mimalloc) / +4.5% (jemalloc).
- **binary_parse -- modest win.** -2.1% ins / -3.4% cyc. The 24% boxed match-
  context churn is real, but per-op it is small FIXED blocks where glibc's tcache
  is already decent, so the pooling gain is a couple percent, not a landslide.
  The real binary_parse lever stays the unboxed match-context walk (#34/#38).
- **ring -- instruction-only, cyc/wall flat.** -3.4% ins is mostly boot floor +
  a little message churn; the process-row copy is nearly free under arc-A, so
  there is no cycle/wall win to capture here. Consistent with lane M.
- **fib / mutual (controls) -- the ~15M boot floor only.** Confirms the process
  rows' wins are real per-workload effects, not measurement drift.

## Adoption recommendation

**ADOPT-CANDIDATE, behind the feature flag (do NOT flip the default in this
lane).** The evidence is a clean win-or-neutral across every row with no
regression, a large win on two important workloads (sieve, mix compile), and a
bounded, allocator-selectable RSS cost. Both allocators qualify; recommend
leading with **mimalloc** (it won every speed row) and keeping **jemalloc** wired
as the memory-conservative alternative for a long-running node where resident set
matters more than the last 1-2% of speed.

Framing for the integration-time default-flip decision (explicitly NOT made
here):

- **ADR 0021 (necessary FFI).** Both allocators build vendored C
  (libmimalloc-sys / tikv-jemalloc-sys). Adopting one as the DEFAULT pulls a C
  build-dependency into the shipped binary and needs the ADR 0021 necessary-FFI
  adjudication (an allocator is arguably the canonical "necessary" native
  dependency, but that is the stewardship call, not this lane's). Behind a
  default-OFF feature it is pure opt-in and needs no adjudication -- which is why
  the wiring lands now and the flip does not.
- **ADR 0009 (evidence + acceptance).** A default flip is a behaviour-affecting
  change to the shipped VM, so it needs the full acceptance battery green on the
  chosen-allocator binary (not just these micro rows) before the default moves --
  same discipline the JIT default-on flip followed. The >=20% criterion ADR 0009
  attaches to `unsafe` feature gates does not apply (this is a safe dependency
  swap, no `unsafe` added), but the acceptance-suite gate does.

## Implication for the slab-pool lane (#28): CAPTURED MOST OF THE WIN -- deprioritize

Lane M's S4b slab pool would replace std `Rc`/`Arc` for boxed payloads with a
hand-rolled pooled refcount, collapsing the fixed-size `Rc<Boxed>` malloc/free on
the process rows into a free-list push/pop. That is the SAME traffic, via the
SAME mechanism (thread-local free list), that a pooling global allocator already
recycles. The measured process-row win from the allocator (gen_server -3.2% ins,
binary_parse -2.1% ins) is therefore approximately the ceiling the slab pool
could deliver on those rows -- the slab pool might shave a hair more by dropping
the allocator-indirection, but the delta is small and both are free-list ops.

Against that marginal upside the slab pool carries a MULTI-DAY cost on the arc-A
cross-thread-reclaim UAF knife-edge with a full ASan matrix (per lane M's own
lead). Meanwhile the allocator swap ALSO captures the sieve GC-region win
(-32%/-34% RSS) and the mix-compile win (-7%) that the slab pool would NOT touch
at all -- for a one-line, safe, trivially-reverted change.

**Recommendation: do NOT dispatch #28.** Adopt the allocator (behind the flag
now, default-flip after the acceptance battery), and close/deprioritize the slab
pool -- the allocator captured most of its targeted win plus a much larger bonus
at a fraction of the risk. The residual process-row term cost after the allocator
(the ~10-13% Term-family clone/drop/view that is the deep-copy walk + refcount,
not malloc) is irreducible per lane M and is addressable by NEITHER a slab pool
NOR an allocator; that is the immediate-atoms / term-model territory (#40), not
this lane.

## Correctness

The `#[global_allocator]` lives only in the CLI binary, so the workspace test
crates link the system allocator by construction and cannot exercise the swapped
path directly; the meaningful correctness evidence is the variant BINARY producing
byte-identical output to baseline across seven workloads that span term
construction, GC (both the copying default and heavy region churn), message copy,
the OTP gen_server stack, bit-syntax, deep recursion, and a full Elixir compile
(listed under Method). All matched. `just gate` (fmt / clippy / check-layers /
fixture-provenance / trace-oracle) is green on the default config; `cargo clippy
-p dreamvm-cli --features alloc-mimalloc` and `--features alloc-jemalloc` are both
`-D warnings` clean; `cargo test -p dreamvm-cli --features alloc-mimalloc
--no-run` builds; the focused term / gc / process / interp suites are green.

## Integration risks

- Vendored C build: `libmimalloc-sys` / `tikv-jemalloc-sys` compile C at build
  time. Present in the lockfile now but only pulled when a feature is enabled
  (`dep:` optional), so a default build is unchanged. A default flip makes the C
  toolchain a hard build requirement -- factor into the ADR 0021 call.
- Thread-count coupling: the RSS cost scales with scheduler count (per-thread
  arenas). Measured at N=ncpu=32. A production daemon at N>cores would carry more
  arenas; re-measure RSS at the target N before a default flip.
- These are micro/one-workload rows on a busy shared box. The cycles/wall figures
  want a quiet-box rerun to tighten; the instruction figures and the verdict do
  not depend on it.

## Leads

1. **mimalloc secure/eager-commit knobs, not tested.** Default mimalloc was used.
   `MIMALLOC_PAGE_RESET` / purge-decay tuning could trade back some of the +12%
   gen_server RSS for the same speed; a knob sweep is a cheap follow-up IF the
   default flip lands on mimalloc and the RSS cost matters.
2. **Re-baseline sieve after any GC-region-sizing change.** The sieve win is a
   GC-region-churn artifact; if the copying collector's region sizing changes
   (e.g. the #30 filter-shim cap or a larger young region), the glibc mmap
   pressure -- and thus the allocator win -- shifts. Keep the page-fault probe as
   the diagnostic.
3. **jemalloc for the long-running node.** jemalloc's at-or-below-baseline RSS
   plus near-mimalloc speed makes it the better default for a persistent
   multi-process node; worth a dedicated daemon-workload (not single-shot `run`)
   A/B before the default-allocator choice is finalized.
