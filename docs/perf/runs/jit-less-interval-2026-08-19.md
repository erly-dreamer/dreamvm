# What a JIT-less DREAM costs: the Slice 5b interval priced, 2026-08-19

Slice 5b disables every generated route, so the shipped binary loses its
default-on JIT until a post-C3 C5 product reopens native execution. That was
decided, and the decision records say so, but nobody had ever measured what the
interval costs. This run makes it a number.

**One variable changes: whether the JIT can execute.** Everything else is held,
including the collector arm.

Every number below is a release build on the shipped **arena** collector arm
(`unsafe-arena`), embedded OTP profile, jemalloc, AMD Ryzen AI MAX+ 395, 32
logical CPUs, `perf stat -e instructions:u,cycles:u,task-clock:u`. The workloads,
their sizes, their fixtures and the boot subtraction are `scripts/perf-counters.sh`'s
maintained rows verbatim, so every row here is comparable to a row on the
performance status page rather than to a new probe invented for this question.

The host carried other agent lanes throughout, with the one-minute load average
ranging from 17 to 294. **Instructions carry the verdict.** The
[load-invariance section](#instructionsu-is-invariant-to-host-load-and-task-clock-is-not)
below measures that choice rather than assuming it.

## The three arms

| arm | binary | what it is |
| --- | --- | --- |
| `jit` | default features | the shipped configuration, hotness threshold 8 |
| `deny` | **the same binary** | `DREAM_JIT_HOTNESS=4294967295`, admits nothing |
| `nojit` | second binary, no `unsafe-jit` | no generated route exists at all |

`deny` is the same-binary control the
[invalidation run](jit-admission-and-invalidation-2026-08-19.md) used, and it is
kept here because it isolates the admission decision from the build. It is not
the arm that answers this question.

All three arms produce identical results on every workload, checked before any
timing was taken. `DREAM_JIT_DUMP_DIR` emits three `.clif` files for `jit` on
`fib` and zero for both other arms, so the arms are what they claim to be.

## Why `nojit` is the interval's shape, not `deny`

This choice moves the answer by 5 to 15%, so it is argued rather than asserted.

ADR 0049 says the shipped executable after 5b "no longer enables a legacy
generated route by default, and an existing `unsafe-jit` feature name or
compiler tool grants no replacement admission", and that "the production
`legacy-owning-term-abi` composition and owning callback, frame, spill, helper,
argument, return, and exception paths are deleted". Those paths are deleted, not
gated, and the default build has no generated route. That is a binary compiled
without the feature, which is `nojit`. `deny` keeps the interpreter's
`LeafJitHook` seam and its `run<const JIT: bool>` split compiled in and merely
refuses to admit anything, which the interval does not.

`deny` is also the cheaper arm on every interpreted row measured here, so
answering off `nojit` is the conservative direction as well as the correct one.

One scope limit is worth stating plainly. 5b replaces the term representation at
the same commit that it disables generated routes, and the B5 kernel that
replaces the arena is not a complete production representation yet, so its cost
cannot be measured today. **This run prices the JIT axis of the interval only,
holding the collector arm fixed at `unsafe-arena`.** The representation axis is
a separate number that the density gate (decision E5) is the right instrument
for.

## The measurement

Marginal instructions per row, boot subtracted, median of three interleaved
rounds. The OTP column was measured in the same session through
`perf-counters.sh`'s own OTP invocation, so the ratios do not lean on a
cross-session column.

| row | `jit` B ins | `deny` B ins | `nojit` B ins | **`nojit`/`jit`** | OTP B ins | `jit`/OTP | `nojit`/OTP |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| tail-call chain | 1.557 | 157.282 | 173.104 | **111.2x** | 2.941 | 0.53 | 58.9 |
| fib | 3.305 | 179.357 | 200.108 | **60.6x** | 2.839 | 1.16 | 70.5 |
| mutual recursion | 14.610 | 766.163 | 851.719 | **58.3x** | 12.009 | 1.22 | 70.9 |
| call_ext BIF | 18.107 | 677.073 | 779.014 | **43.0x** | 27.949 | 0.65 | 27.9 |
| call_ext | 15.770 | 487.168 | 542.312 | **34.4x** | 6.522 | 2.42 | 83.2 |
| sieve | 4.361 | 5.427 | 6.073 | **1.39x** | | | |
| gen_server | 42.104 | 41.955 | 44.538 | **1.06x** | 3.226 | 13.05 | 13.8 |
| ring | 12.586 | 12.654 | 13.352 | **1.06x** | 2.084 | 6.04 | 6.4 |

Two rows outside the counter rig, measured the same way. The CLI one-liners are
whole-process costs with no boot subtraction, because there the boot is the
workload.

| row | `jit` B ins | `nojit` B ins | `nojit`/`jit` |
| --- | ---: | ---: | ---: |
| `dreamvm elixir -e 'IO.puts(Enum.sum(1..100))'` | 1.869 | 1.889 | 1.01x |
| `dreamvm erl -noshell -eval` one-liner | 1.450 | 1.489 | 1.03x |
| `compile:forms/2`, from the [invalidation run](jit-admission-and-invalidation-2026-08-19.md) | 2.625 | 1.715 | **0.65x** |

## Time, on a quiet host

The verdict above is instructions. Time is reported separately because it needed
a quiet host to be worth reporting at all. These rows are a second two-round
sweep taken at one-minute load averages of 2.94 to 19.3, median 6.96, after the
other lanes' parallel test stage drained. Its instruction column reproduces the
three-round sweep to within 0.019% on every cell, so it is the same measurement
with usable time attached.

| row | `jit` task-clock | `nojit` task-clock | ratio | `jit` B cycles | `nojit` B cycles | ratio |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| tail-call chain | 58.5 ms | 6 907.3 ms | 118.1x | 0.270 | 34.498 | 127.8x |
| call_ext BIF | 483.8 ms | 41 440.0 ms | 85.7x | 2.322 | 181.068 | 78.0x |
| mutual recursion | 589.4 ms | 39 332.1 ms | 66.7x | 2.883 | 191.281 | 66.3x |
| call_ext | 379.1 ms | 24 671.7 ms | 65.1x | 1.887 | 121.094 | 64.2x |
| fib | 170.6 ms | 8 687.7 ms | 50.9x | 0.684 | 42.884 | 62.7x |
| sieve | 222.3 ms | 408.7 ms | 1.8x | 0.930 | 1.644 | 1.8x |
| gen_server | 3 271.1 ms | 3 354.1 ms | 1.0x | 16.246 | 16.753 | 1.0x |
| ring | 991.7 ms | 1 011.6 ms | 1.0x | 4.982 | 5.095 | 1.0x |

Time does not simply track instructions. `call_ext BIF` retires 43.0x the
instructions and takes 85.7x the time; `call_ext` is 34.4x against 65.1x. On
those rows the interpreted path is slower per instruction as well as longer, so
**a wall-clock harness will see a larger regression than the instruction table
predicts.** The flat rows stay flat on every counter.

The compile row is the interval's only outright gain, and it is a large one.
That run established that a `code:load_binary/3` between compiles throws the
entire JIT cache away, so on a compile-plus-load loop the JIT costs 66.3% more
instructions than admitting nothing. Removing it removes that loss.

## What the numbers say

**The JIT is carrying DREAM's entire compute story.** Without it the interpreter
alone lands at 28x to 83x OTP on the dispatch-bound rows, and the low end of
that range is call_ext BIF, where OTP is itself doing real O(n) work in
`erlang:++/2` rather than DREAM doing less. That band is not a surprise in
isolation: the status page independently puts interpreted library code and the
`compile:forms/2` row at 40x to 70x. What it means is that `tail-call chain` at
0.53x OTP, `call_ext BIF` at 0.65x, and `fib` at 1.16x read as near or better
than OTP today **only** because of the JIT. Take it away and they read 58.9x,
27.9x and 70.5x.

**The interval is a cliff on some code and a no-op on the rest.** The split is
not "compute versus I/O". It is what dominates the row:

- **Dispatch-bound rows fall off the cliff, 34x to 111x.** Tight self and mutual
  recursion, a tail-call chain, and cross-module call loops are exactly what the
  JIT compiles into native loops. Interpreted, every iteration is a dispatch.
- **Term-construction and GC-bound rows barely move.** Sieve is the sharpest
  demonstration: it is a compute workload, it is the worst row on the
  wall-clock table at 14.92x OTP, and denying the JIT costs it 39%, not 3900%.
  Its cost was never dispatch.
- **Process and message rows do not move at all.** ring and gen_server are 1.06x,
  and the same-binary `deny` arm is 1.005x and 0.996x, so even that 6% is the
  cross-binary interpreter difference described below rather than the JIT.
  `jit-net-win.md` predicted this: the JIT was a 2 to 3% regression on pure
  message passing, which is why ADR 0024 needed an argument to flip it on.
- **Module-loading phases do not move.** Both CLI one-liners are within 3% on
  instructions, and on a quiet host their end-to-end task-clock is 216 ms
  against 228 ms for the Erlang one-liner and 328 ms against 275 ms for the
  Elixir one, so CLI latency is unchanged in any direction a user would notice.
  The
  invalidation run explains why: 40 epoch clears during an `elixir -e` boot
  compile 9 functions for 8 ms, so the JIT is already effectively absent there.
- **Compile-heavy work gets faster.** 0.65x.

## `instructions:u` is invariant to host load, and task-clock is not

This section is for every future lane, not only for E6. `perf-counters.sh`'s
header asserts that "on a busy box, `instructions:u` is deterministic to ~0.02%
while wall time swings several percent". This sweep measures that claim, because
it ran straight through another lane's saturation harness and a cold
full-workspace build.

Per-cell instruction spread across the three rounds, against the one-minute load
average each cell spanned:

| cell | min instructions | max instructions | spread | loadavg1 range |
| --- | ---: | ---: | ---: | --- |
| mutual / `deny` | 766 258 630 096 | 766 258 938 647 | 0.00004% | 37.1 to 293.6 |
| fib / `nojit` | 200 200 567 058 | 200 200 576 646 | 0.000005% | 41.8 to 228.4 |
| call_ext / `nojit` | 542 404 087 191 | 542 404 127 462 | 0.000007% | 22.6 to 193.4 |
| tail-call chain / `jit` | 1 651 778 051 | 1 651 804 068 | 0.0016% | 20.9 to 75.6 |
| gen_server / `deny` | 42 047 807 783 | 42 055 182 546 | 0.0175% | 24.3 to 67.6 |
| boot / `deny` | 95 154 111 | 95 281 801 | 0.1342% | 33.2 to 135.1 |

**The worst cell in the sweep is 0.134%, and it is boot**, a 95 M row where the
subtraction is itself the variance. Every workload row is at or under 0.02%, and
the largest rows reproduce to better than one part in a million across an
eightfold load swing.

The strongest form of the result is across the two sweeps rather than inside
one. The three-round sweep ran through the saturation, at loadavg 17 to 294; the
colour sweep ran after it drained, at loadavg 2.94 to 19.3. Their instruction
medians agree cell for cell:

| cell | loaded median | quiet median | delta |
| --- | ---: | ---: | ---: |
| call_ext / `deny` | 487 263 110 745 | 487 263 086 712 | 0.000005% |
| mutual / `nojit` | 851 811 432 722 | 851 811 306 305 | 0.00001% |
| call_ext BIF / `jit` | 18 202 701 497 | 18 202 726 056 | 0.0001% |
| ring / `jit` | 12 681 240 755 | 12 681 900 354 | 0.005% |
| gen_server / `jit` | 42 198 930 280 | 42 202 465 120 | 0.008% |
| fib / `deny` | 179 452 435 329 | 179 486 901 290 | 0.019% |

Worst disagreement between a saturated host and a quiet one, across 24 cells:
0.019%.

The same samples show the other half. Across both sweeps, `fib` / `nojit`
retired an instruction count that never moved past the sixth digit while its
task-clock read 28 298 ms at loadavg 228, 11 799 ms at loadavg 42, and 8 662 ms
at loadavg 8.7: a factor of 3.3 on unchanged work, with cycles moving 1.8x.

So: on this host, an `instructions:u` A/B does not need a quiet box, and a
task-clock or cycles A/B is worthless without one. A pool lane can measure
instruction counts against other running lanes and be believed. It cannot
measure time.

## Cross-binary interpreter difference, reported not chased

The invalidation run recorded, unattributed, that with admission disabled the
`unsafe-jit` build retired 8.0% **fewer** instructions per compile than the
build without the feature. It reproduces here, it is structural, and it is not
confined to the compile workload:

| row | `nojit` / `deny` |
| --- | ---: |
| call_ext BIF | 1.151 |
| call_ext | 1.113 |
| fib | 1.116 |
| mutual recursion | 1.112 |
| tail-call chain | 1.101 |
| gen_server | 1.062 |
| ring | 1.055 |
| sieve | 1.119 |
| **boot** | **0.972** |

On every interpreted row the build **with** the JIT feature runs the interpreter
5 to 15% more cheaply than the build without it, and boot is the sole inversion,
which is the JIT's own startup cost showing up where it should. Two
monomorphizations of the dispatch loop against one is the obvious suspect (the
`run<const JIT: bool>` split described in `jit-net-win.md`), but attribution is
not established here and this run does not need it: its only consequence for E6
is that a same-binary control understates the interval, which is why the verdict
is drawn off `nojit`. The mechanism stays queued.

## What this means for sequencing

**Recommendation: the interval's cost does not by itself justify resequencing
the arc, but it does require two things before the 5b centre commit, and one of
them is not currently planned.**

The question the numbers reframe is not "how expensive is the interval" but
"what compute-bound BEAM code runs during it". On the evidence above:

1. **DREAM's own development loop gets faster, not slower.** Compiling Erlang and
   Elixir, module loading, and CLI startup are the interval's flat or winning
   rows, and the compile row wins outright at 0.65x. The work the arc itself
   does during the interval is precisely the work the JIT was already losing.
2. **Nothing user-facing is at stake, because there are no users.** DREAM is
   internal and pre-release. The interval's cost is paid by benchmarks and by
   whoever runs a compute-heavy workload deliberately.
3. **Process, message, socket and term-construction work is unaffected**, and
   that is the work C1 and C3 are actually changing. The rows the arc must not
   regress are the rows the interval does not touch.

So the interval is affordable, and "finish C3 first to shorten it" is not
justified by the magnitude. Compressing C3 after 5b remains sensible for the
reasons already recorded, but this measurement is not a new argument for it.

**What the interval does break is the arc's own regression detector, and that is
the actionable finding.** Every compute row moves by 34x to 111x at the 5b-1
commit. A term-kernel regression of any plausible size is invisible underneath
that, so the maintained baseline stops being able to answer "did the cut break
anything" on exactly the commit where that question matters most. Two
requirements follow:

- **Retake the maintained baseline rows in the `nojit` configuration before
  5b-1, so the interval has a like-for-like comparator.** This run does that for
  the seven CPU rows; the subsystem rows need the same treatment. Without it,
  the first post-5b measurement has nothing to be compared against.
- **Decide the interim preflight shape in 5b-0, as the term assessment already
  recommends.** Preflight's `unsafe-jit` stages and the release JIT sieve
  regression stage cannot survive the cut unchanged. Note additionally that the
  test-deadline and nextest slow-timeout budgets are calibrated against JIT-on
  wall times, and any compute-bound test will run 34x to 111x slower during the
  interval.

One further point belongs in the decision rather than in the plan. The interval
does not end when C5 lands. ADR 0024 as amended says the replacement product "is
initially default-off and inherits none of ADR 0024's evidence", and becomes
default-on "only through an explicit later decision". So the interval ends at a
second evidence gate and a second default flip, not at a merge. Sizing it as
"until C5" understates it.

## Reproducing

Two release binaries, built from the same tree:

```sh
# the jit and deny arms
cargo build --release -p dreamvm-cli --bin dreamvm
# the nojit arm
cargo build --release -p dreamvm-cli --bin dreamvm --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc
```

The harness, the OTP side, the CLI-latency probe and the reduction script are
the `-harness.sh`, `-otp.sh`, `-cli.sh` and `-analyse.py` sidecars beside this
record. The raw per-sample censuses, each carrying its own one-minute load
average, are the `-samples.tsv` (three-round verdict sweep, saturated host),
`-colour-samples.tsv` (two-round time sweep, quiet host), `-otp-samples.tsv`,
`-sieve-samples.tsv`, `-cli-samples.tsv` and `-cli-samples-quiet.tsv` sidecars.
Everything except the first two carries ISO start and end timestamps per sample.
**No instrumentation was added to the tree**: `DREAM_JIT_HOTNESS` and
`DREAM_JIT_DUMP_DIR` are the existing perf-lab controls, and the harness only
invokes the two binaries.

The OTP side reproduces the status page's maintained OTP column to within 1.42%
and mostly within 0.1% (fib 2.839 B against 2.841 B, call_ext 6.522 B against
6.525 B), which validates the rig across sessions. The DREAM `jit` column does
not match the page's August 2 DREAM column as closely, most visibly on
tail-call chain (1.557 B here against 2.119 B) and ring (12.586 B against
10.729 B). Those are tree movements between August 2 and today on the DREAM side
alone, and the `jit` column here is the same-session comparator for the other
two arms rather than a restatement of the page.
