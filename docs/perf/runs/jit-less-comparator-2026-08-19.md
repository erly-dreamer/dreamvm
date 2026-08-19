# The JIT-less comparator, extended to the subsystem, daemon and application rows, 2026-08-19

Decision E6 priced the Slice 5b interpreter-only interval and ruled it
affordable, but it found a blocker that had not been written down: every compute
row moves by 34x to 111x at the single 5b-1 commit, so a term-kernel regression
of any plausible size is invisible underneath it. The arc's own "we proved it
broke nothing" evidence stops working on the exact commit where it matters most.

The fix is a like-for-like comparator: the maintained baselines retaken in the
JIT-less configuration, before the 5b centre commit.
[The interval record](jit-less-interval-2026-08-19.md) does that for the seven
CPU rows. **This record does it for the subsystem rows, the daemon rows and the
application compiler rows.**

Everything here is a release build on the shipped **arena** collector arm
(`unsafe-arena`), embedded OTP profile, jemalloc, AMD Ryzen AI MAX+ 395, 32
logical CPUs, `perf stat -e instructions:u,cycles:u,task-clock:u`. Row
expressions, sizes, fixtures, staged ebin and boot subtraction are
`scripts/perf-subsystems.sh`'s, `scripts/perf-daemon.sh`'s and
`scripts/perf-macro.sh`'s maintained definitions verbatim, so every row is
comparable to a row on the performance status page.

**One variable changes: whether the JIT can execute.** The collector arm is held
fixed, as E6 held it. This prices the JIT axis of the interval only. The
representation axis that 5b changes at the same commit is a separate number and
the density gate (decision E5) is its instrument.

## The arms

| arm | binary | what it is |
| --- | --- | --- |
| `jit` | default features | the shipped configuration, hotness threshold 8 |
| `deny` | **the same binary** | `DREAM_JIT_HOTNESS=4294967295`, admits nothing |
| `nojit` | second binary, no `unsafe-jit` | no generated route exists at all |
| `otp` / `oracle` | the `mise.toml`-pinned OTP 29.0.5 and Elixir 1.20.3 | the cross-VM column, same eval string |

`nojit` carries the verdict, for the reason E6 argued: ADR 0049 deletes the
owning callback, frame, spill, helper, argument, return and exception paths
rather than gating them, so the feature-off binary is the shape 5b produces, and
it is also the conservative arm because `deny` is cheaper on every interpreted
row. `deny` is kept because it separates the admission decision from the build,
which turns out to matter on exactly one subsystem row.

Both binaries were rebuilt from this tree before measuring. `DREAM_JIT_DUMP_DIR`
emits three `.clif` files for `jit` on `fib` and zero for `deny` and `nojit`, so
the arms are what they claim to be. Every row's answer was checked equal across
all four arms before any timing was taken.

## Subsystem rows

Marginal instructions per row, per-arm boot subtracted at the row's own
scheduler count, median of five interleaved rounds. `counters_add` appears
twice because the maintained rig runs it at `+S1` and `+S4`.

| row | `jit` B ins | `deny` B ins | `nojit` B ins | **`nojit`/`jit`** | OTP B ins | `jit`/OTP | `nojit`/OTP |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| counters add, +S1 | 11.896 | 54.522 | 59.778 | **5.03x** | 2.884 | 4.12 | 20.73 |
| counters add, +S4 | 11.898 | 54.530 | 59.787 | **5.02x** | 2.884 | 4.13 | 20.73 |
| binary parse | 139.013 | 146.905 | 153.122 | 1.10x | 2.740 | 50.74 | 55.89 |
| timer churn | 4.885 | 4.938 | 5.250 | 1.07x | 1.378 | 3.55 | 3.84 |
| TLS record | 1.630 | 1.630 | 1.640 | 1.01x | 3.042 | 0.54 | 0.54 |
| socket receive, binary | 2.334 | 2.333 | 2.334 | 1.00x | 3.814 | 0.61 | 0.61 |
| socket receive, list | 38.392 | 38.391 | 38.392 | 1.00x | 7.516 | 5.11 | 5.11 |
| zlib codec | 2.355 | 2.355 | 2.356 | 1.00x | 2.548 | 0.92 | 0.92 |
| ETF round trip | 12.546 | 12.550 | 12.552 | 1.00x | 2.730 | 4.60 | 4.60 |

**The subsystem tier is almost entirely flat, and it has exactly one row that is
not.** Five of the nine rows move by 1% or less, several of them agreeing to
four significant figures across all three DREAM arms; two more move by under
10%. The exception is `counters add`, which costs 5.03x without the JIT, at both
scheduler counts and to three digits.

`counters add` is the only subsystem row whose work is a tight BEAM loop. The
fixture runs four workers, each performing three million `counters:add/3` calls
from an Erlang loop, and that loop is what the JIT compiles. The same-binary
`deny` arm already costs 4.58x, so the JIT itself, not the build, owns that
factor. It sits between the two regimes E6 found: a fifth of the cost of the
pure dispatch rows, because the counter BIF does real work per iteration, and
five times the cost of anything else in this tier.

`binary parse` looks like a third regime and is not. Its 1.10x splits into 1.057
from admission (`deny`/`jit`) and 1.042 from the cross-binary interpreter
difference. The AOT and JIT attribution study already established why the
generated body cannot be worth much here: it accounted for 0.65% of AOT samples
and 1.22% of JIT samples, with the cost living in bit-match helpers, match-context
handling and term copying. Removing the JIT removes about what that study
predicted.

### The cross-binary interpreter difference tracks the interpreted fraction

E6 recorded, unattributed, that the `unsafe-jit` build runs the interpreter 5%
to 15% more cheaply than the build without the feature, and queued the mechanism
separately. This tier is not asked to explain it, but it constrains it for free,
because these rows vary in how much of their work is interpreter dispatch at
all:

| row | `nojit`/`deny` | where the work is |
| --- | ---: | --- |
| socket receive, binary | 1.000 | Rust socket and binary BIFs |
| socket receive, list | 1.000 | Rust list construction and GC |
| zlib codec | 1.000 | Rust codec BIFs |
| ETF round trip | 1.000 | Rust term encode and decode |
| TLS record | 1.006 | rustls, plus a short handshake |
| binary parse | 1.042 | shared bit-match command engine |
| timer churn | 1.063 | timer wheel, plus an Erlang driver loop |
| counters add | 1.096 | a tight Erlang loop around a BIF |

The offset is not a constant tax on the binary. It is zero on rows whose work
happens in Rust and rises monotonically with the share that runs through the
interpreter's dispatch loop, reaching E6's band only on the row that is almost
entirely a BEAM loop. That is consistent with the queued `run<const JIT: bool>`
suspicion and inconsistent with a whole-binary explanation such as allocator or
link-order luck. **Recorded, not chased**, per the standing split.

## Daemon rows

The daemon rig drives both VMs through their `erl -noshell -eval` front door at
matched `+S N`, so DREAM boots its real scheduler pool rather than the hardwired
`N=1` path the single-process rigs use. Marginal instructions, per-arm boot
subtracted at each scheduler count, median of five interleaved rounds.

| row | `jit` B ins | `deny` B ins | `nojit` B ins | **`nojit`/`jit`** | OTP B ins | `jit`/OTP | `nojit`/OTP |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| fib, +S1 | 2.590 | 111.275 | 124.102 | **47.9x** | 1.902 | 1.36 | 65.3 |
| fib, +S2 | 2.586 | 111.283 | 124.106 | **48.0x** | 1.897 | 1.36 | 65.4 |
| fib, +S4 | 2.585 | 111.291 | 124.114 | **48.0x** | 1.898 | 1.36 | 65.4 |
| mixed, +S1 | 64.965 | 173.898 | 190.442 | **2.93x** | 6.265 | 10.37 | 30.4 |
| mixed, +S2 | 65.458 | 174.342 | 190.788 | **2.91x** | 6.212 | 10.54 | 30.7 |
| mixed, +S4 | 65.466 | 174.349 | 190.876 | **2.92x** | 6.233 | 10.50 | 30.6 |
| ping-pong, +S1 | 61.065 | 61.070 | 64.538 | 1.06x | 4.404 | 13.87 | 14.7 |
| ping-pong, +S2 | 61.519 | 61.513 | 65.024 | 1.06x | 4.393 | 14.00 | 14.8 |
| ping-pong, +S4 | 61.592 | 61.512 | 64.909 | 1.05x | 4.414 | 13.95 | 14.7 |

The `jit`/OTP column tracks the maintained daemon table from the August 2 full
baseline across a seventeen-day gap and an OTP pin bump: ping-pong 13.87, 14.00
and 13.95 against 13.88, 14.08 and 14.02, within 0.6%; fib 1.36 against 1.34,
within 1.5%; mixed 10.37, 10.54 and 10.50 against 10.07, 10.27 and 10.26, within
3.0%. Note that the maintained rows were taken against OTP 29.0.1, which
`scripts/perf-daemon.sh` still hardcodes, and these against the 29.0.5 pin.

**The daemon tier reproduces the CPU tier's split, and it reproduces it at every
scheduler count.** Process and message work is flat, compute falls off the
cliff, and the row that deliberately mixes them lands where the two pure rows
predict. Nothing about the split depends on `+S`: the three scheduler counts
agree to within 1% on every arm, which is what should happen when the variable
being changed is code generation rather than scheduling.

- **`ping-pong` moves 1.05x to 1.06x, and the JIT owns none of it.** The
  same-binary `deny` arm is 0.999 to 1.000, so the entire 5% to 6% is the
  cross-binary interpreter difference. This is the third independent
  confirmation, after `ring` and `gen_server`, that **the JIT is worth nothing
  on process and message delivery**, which is what `jit-net-win.md` predicted
  and what ADR 0024 had to argue around.
- **`fib` is a pure dispatch row and behaves like one**, at 47.9x. That sits
  inside E6's 34x to 111x band, and close to the CPU tier's `fib` at 60.6x; the
  difference is `fib(36)` here against `fib(37)` there, plus the `erl` front
  door's much larger boot.
- **`mixed` is the useful row**, because it is the only one in any tier that is
  deliberately part cliff and part plain: one hot compute process co-resident
  with a ping-pong pair. It costs 2.92x. That is what the components predict
  (the JIT-less fib and ping-pong legs sum to 188.6 B against a measured 190.4 B
  at `+S1`), and it is the shape a real mixed workload will see during the
  interval: **not 48x, and not 1.06x, but wherever its own compute share puts
  it.**

One caveat on precision. The process and message rows carry more instruction
jitter than the compute rows: `ping-pong`'s per-cell spread across five rounds
reaches 2.0%, against 0.15% or less on every `fib` cell. Scheduler wakeups and
message-queue interleaving are not perfectly deterministic. A 1.06x reading on
these rows is solid; a 1.02x reading would not be distinguishable from noise.

## Application compiler rows

Median of three interleaved rounds, on Elixir 1.20.3 against the pinned OTP
29.0.5. Two shapes are given because the maintained page reports these rows as
whole-process costs while the rest of this record is control subtracted. The
control for each row is the same launcher doing nothing: the EEx probe at zero
expressions, an `IO.puts` in the Plug tree, and a Mix no-op compile on an
already-built tree.

Whole process, the maintained page's shape:

| row | `jit` B ins | `deny` B ins | `nojit` B ins | **`nojit`/`jit`** |
| --- | ---: | ---: | ---: | ---: |
| EEx-200 | 93.192 | 91.079 | 98.460 | 1.06x |
| Plug.Debugger | 300.637 | 299.176 | 314.934 | 1.05x |
| Mix app rebuild | 52.815 | 42.662 | 45.941 | **0.87x** |
| `elixir` boot control | 9.153 | 6.464 | 6.814 | **0.74x** |
| Mix no-op control | 5.070 | 4.546 | 4.728 | 0.93x |

Control subtracted, this record's shape:

| row | `jit` B ins | `deny` B ins | `nojit` B ins | **`nojit`/`jit`** | `deny`/`jit` |
| --- | ---: | ---: | ---: | ---: | ---: |
| EEx-200 | 84.039 | 84.615 | 91.646 | 1.09x | 1.007 |
| Plug.Debugger | 298.511 | 297.058 | 312.733 | 1.05x | 0.995 |
| Mix app rebuild | 47.745 | 38.116 | 41.213 | **0.86x** | **0.798** |

Every arm produced identical output: all three DREAM arms compiled
`Elixir.Plug.Debugger` to the same 216,432 BEAM bytes, the EEx probe verified
its own rendered SHA-256, and every Mix rebuild reproduced the oracle's app
artifact set after reporting the expected `Compiling N files (.ex)` work.

**The application tier is the interval's win, and the win is larger on a real
build than on the synthetic probes.**

- **The JIT is worth nothing on a single-shot compile.** On EEx-200 the
  same-binary `deny` arm costs 1.007, and on Plug.Debugger it is 0.995, which is
  slightly cheaper than admitting. Both rows' `nojit` figures, 1.09x and 1.05x,
  are the cross-binary interpreter difference and not the JIT.
- **The JIT costs 25% on a real Mix rebuild.** `deny` is 0.798 of `jit` on the
  same binary, and removing the feature entirely lands at 0.86x. This is the
  [invalidation defect](jit-admission-and-invalidation-2026-08-19.md) at real-
  workload scale: a Mix compile publishes module after module, every publication
  moves the VM-global code-load epoch, and `CraneliftLeafJit::sync_epoch` throws
  the whole cache away each time. The `compile:forms/2` probe measured 0.65x for
  the same reason; this is the same result on a workload nobody constructed for
  it.
- **The JIT costs 34% on an Elixir boot and returns nothing for it.** The
  `elixir` boot control is the sharpest single number in this record: 9.153 B
  instructions with the JIT against 6.814 B without, a `nojit`/`jit` of 0.74.
  The invalidation run explains it exactly: 40 epoch clears during an
  `elixir -e` boot compile nine functions, so the admission machinery runs, pays
  for itself repeatedly, and is cleared before anything it produced can be
  reached.
- **The Mix rebuild against the oracle is 39.36x on instructions with the JIT
  and 33.97x without**, control subtracted. That is a new number in a new
  metric, not a restatement of the maintained 18.90x, which is a wall-clock
  ratio on a host this one was not.

## What the numbers say

**E6's requirement 2 is satisfied for these three tiers.** Every maintained row
in the subsystem, daemon and application-compiler tiers now has a JIT-less
number beside its JIT-on number, taken in one session, on one tree, with one
variable changed. After 5b-1 lands, the question "did the cut break anything"
is answerable: compare against the `nojit` column here, not against the JIT-on
baseline the page carries.

**The two-regime shape held, but three tiers were enough to show that it is
really a spectrum, and the ordering variable is legible.** E6 saw a cliff on
dispatch-bound execution and a flat plain everywhere else, with `compile:forms/2`
as a lone outlier going the other way. Twenty-one more rows fill that gap in:

| behaviour | `nojit`/`jit` | rows |
| --- | ---: | --- |
| cliff | 34x to 111x | CPU tier's five call and recursion rows; daemon `fib` at 48x |
| middle | 2.9x to 5.0x | subsystem `counters add` at 5.0x; daemon `mixed` at 2.9x |
| plain | 1.00x to 1.10x | every other subsystem row; daemon `ping-pong`; EEx-200; Plug.Debugger |
| gain | 0.65x to 0.87x | `compile:forms/2` at 0.65x, `elixir` boot at 0.74x, Mix app rebuild at 0.87x |

The variable that orders the whole table is **what share of the row is a tight
interpreted BEAM loop.** Rows whose work happens in Rust BIFs do not move at
all. Rows that are almost entirely a BEAM loop fall off the cliff. `counters
add` and `mixed` sit in the middle because they are genuinely part loop and part
something else, and `mixed`'s cost is arithmetically what its two components
predict. The same variable explains the cross-binary interpreter difference,
which is 1.000 on the Rust-bound rows and 1.096 on the most loop-bound one.

**The gain regime is bigger than E6 could see, and it is worth stating
plainly.** E6 had one compile row at 0.65x. This run adds two more, and one of
them is not a probe: a real Mix application rebuild is 14% cheaper without the
JIT feature and 20% cheaper with admission denied in the same binary, and an
Elixir boot is 26% cheaper. Every one of those is the VM-global cache
invalidation defect. **Slice 5b makes DREAM's own build and boot loop faster,
and the amount is now measured on the workload the arc actually runs.**

**Nothing in these three tiers changes E6's ruling.** The rows the runtime arc
is changing, process and message machinery and term construction, are the rows
that do not move: `ping-pong` at 1.05x to 1.06x with the JIT owning none of it,
`ETF round trip` and both socket rows at 1.00x. The one subsystem row that does
move by a real factor, `counters add`, is a BEAM loop around a BIF, and it is
not on the runtime arc's path.

## Time, on a quiet host

The verdict above is instructions. The three verdict sweeps ran from a
one-minute load average of 5.5 to 167. A second, shorter two-arm sweep of the
subsystem and daemon rows was taken afterwards at loadavg 5.5 to 11.5, once the
other lanes drained, so that the time column is worth reporting at all. Its
instruction column reproduces the verdict sweep cell for cell, which is what
makes it the same measurement with usable time attached.

| row | `jit` task-clock | `nojit` task-clock | ratio | ins ratio |
| --- | ---: | ---: | ---: | ---: |
| daemon fib, +S4 | 92.4 ms | 5 618.1 ms | **60.8x** | 48.0x |
| daemon fib, +S2 | 97.1 ms | 5 717.9 ms | **58.9x** | 48.0x |
| daemon fib, +S1 | 102.9 ms | 5 737.1 ms | **55.7x** | 48.0x |
| counters add, +S1 | 646.3 ms | 3 248.2 ms | 5.0x | 5.0x |
| counters add, +S4 | 638.2 ms | 3 009.3 ms | 4.7x | 5.0x |
| daemon mixed, +S4 | 12 597.6 ms | 19 377.1 ms | 1.5x | 2.9x |
| daemon mixed, +S1 | 12 379.2 ms | 18 148.8 ms | 1.5x | 2.9x |
| binary parse | 8 586.4 ms | 10 182.7 ms | 1.2x | 1.1x |
| socket receive, list | 2 161.3 ms | 2 200.9 ms | 1.0x | 1.0x |
| daemon ping-pong, +S1 | 11 962.5 ms | 11 726.5 ms | 1.0x | 1.1x |
| ETF round trip | 824.3 ms | 798.1 ms | 1.0x | 1.0x |

**Time does not track instructions on the cliff rows, and it overshoots in the
same direction E6 found.** Daemon `fib` retires 48.0x the instructions and takes
55.7x to 60.8x the time, so the interpreted path is slower per instruction as
well as longer. The consequence E6 drew for the interim preflight shape holds
here too and now covers the daemon rig: **a wall-clock harness or a test
deadline sees more than the instruction table predicts on any dispatch-bound
row.** `mixed` goes the other way, at 1.5x wall against 2.9x instructions,
because its ping-pong leg is bounded by message round trips rather than by
retirement rate.

Four subsystem rows are omitted from that table because their boot subtraction
is not usable on time. `socket receive, binary`, `TLS record`, `zlib codec` and
`timer churn` all have net task-clocks of the same order as the roughly 180 ms
boot they subtract, so their time ratios swing between 0.45 and 0.85 with no
instruction movement at all. Their instruction rows are sound; their time rows
are subtraction noise, and reporting a 0.45x there would be inventing a result.

The application sweep is the one verdict sweep that ran on a quiet host
throughout, at loadavg 7.5 to 15.8, so its own time column is usable as colour:
EEx-200 is 1.08x on task-clock against 1.09x on instructions, Plug.Debugger
0.97x against 1.05x, and the Mix rebuild 0.72x against 0.86x. The gain rows are
gains on time as well.

The task-clock and cycle columns in the subsystem and daemon verdict censuses
(`-subsys-samples.tsv`, `-daemon-samples.tsv`) are **contaminated and must not
be quoted.** The clearest demonstration is `socket receive, binary` in the
loaded sweep: the two arms agree on instructions to four significant figures and
its task-clock ratio still reads 0.71.

## `instructions:u` load invariance, re-tested on I/O and timer rows

E6 measured `instructions:u` to be invariant to host load across a swing from
loadavg 3 to 294, on seven compute rows. That result is what let these sweeps
run against other lanes instead of waiting for a quiet box, so it is worth
re-testing on workloads it was not established on: sockets, TLS, zlib, timers,
a real scheduler pool, and a Mix build.

The strongest form is across the two sweeps rather than inside one. The verdict
sweeps ran at loadavg 5.6 to 167.1; the colour sweep ran afterwards at 5.5 to
11.5. Their per-cell instruction medians agree:

| tier | cells compared | worst disagreement | where |
| --- | ---: | ---: | --- |
| subsystem | 22 | 0.590% | `timer churn` |
| daemon | 24 | 0.299% | `ping-pong`, `+S4` |
| both, excluding `timer churn` | 44 | 0.299% | |

**`timer churn` is the one genuine exception, and it is an exception about the
workload rather than about the counter.** Its per-cell spread inside the verdict
sweep is 11.6% to 14.4%. The fixture arms 200,000 timers and builds its
reference list against a fixed 300 ms deadline, so under load a different number
of timers fires inside the window and the VM genuinely does a different amount
of work. The counter is reporting that honestly. The maintained rig already
flags this row as boot-sensitive; it is also deadline-sensitive, and its 1.07x
should be read as "flat, within a noisy row" rather than as a 7% figure.

Everything else reproduces E6's result on new ground. Per-cell spread across
five rounds is at or under 0.35% on every subsystem row, at or under 2.0% on the
daemon's process and message rows, at or under 0.23% on every daemon compute
row, and at or under 0.31% on every application row, over a loadavg range of
5.5 to 167.

The rule to carry forward is one clause narrower than "instructions do not care
about load": **instructions do not care about load when the work is fixed.** A
deadline-driven or timeout-driven workload does not have fixed work, and no
counter can rescue that. Process and message rows sit in between, carrying about
2% of scheduling jitter, which is small enough for a 1.06x verdict and too large
for a 1.02x one.

## Two maintained rows have moved a long way since 2026-08-02, in opposite directions

This is incidental to the JIT question and it is reported prominently because
anyone reading the subsystem tier will otherwise compare today's JIT-less number
against an August 2 JIT-on number and reach a wrong conclusion.

| row | status page, 2026-08-02 | this run, `jit` arm | movement |
| --- | ---: | ---: | ---: |
| binary parse | 47.174 B ins, 17.27x OTP | 139.013 B ins, 50.74x OTP | **2.95x worse** |
| socket receive, list | 362.725 B ins, 48.25x OTP | 38.392 B ins, 5.11x OTP | **9.4x better** |

Both are DREAM-side movements, and the evidence that they are movements rather
than rig differences is the OTP column: on these two rows it reproduces the
status page to within 0.33% and 0.03% (2.740 B against 2.731 B, and 7.516 B
against 7.518 B). The same run of the maintained `scripts/perf-subsystems.sh`
verbatim, not this harness, reports 139.023 B and 38.396 B, so the harness is
not the cause either.

Six of the tier's nine OTP cells reproduce the page to within 0.35%. The three
that do not are `timer churn` at 2.40% and the two `counters add` rows at 2.60%
and 3.05%, and there is a reason to expect exactly those: the August 2 table
predates the OTP pin bump of August 7, so its OTP column was taken on 29.0.1 and
this one on 29.0.5, and `timer churn` is the tier's deadline-sensitive row. That
cross-version gap is worth knowing when reading any OTP cell of the August 2
table, and it does not touch the two DREAM-side movements above, whose own OTP
cells moved by 0.33% and 0.03%.

The row definitions have not changed: `BINPARSE_BYTES`, `BINPARSE_ITERS`,
`SOCK_PKTSIZE` and `SOCK_COUNT` are untouched since the baseline, and the OTP
pin bump regenerated `subsys_binparse.beam` and `subsys_socket.beam` at
identical byte lengths with C BEAM's cost on them unchanged.

**Neither movement was bisected here.** Attributing them is real work and it is
not this lane's question; both are carried into the backlog with these numbers
attached. The binary-parse direction is the one that matters: it is a regression
of roughly the size of the checked unique match-context projection that the
August 2 ownership repair landed, on a row that ADR 0023 keeps active through
v0.8.

## What this run does not cover, named rather than omitted

- **The AOT and JIT attribution rows** under the subsystem tier have no JIT-less
  counterpart by construction. They are attribution studies of generated native
  code, and the JIT-less configuration generates none. 5b removes their subject,
  not just their advantage.
- **The Mix application-rebuild row's maintained metric is wall time**, produced
  by `scripts/perf-macro.sh`'s own paired sampler with its rounds and manifest
  gates. This run measures the same subjects with `instructions:u` through its
  own driver, because that is the metric E6's method is built on and the one
  that survives a shared host. So the 39.36x and 33.97x instruction ratios here
  are a JIT comparator, not a restatement of the maintained 18.90x wall ratio,
  and the two should not be read against each other. A wall retake belongs to
  `perf-macro.sh` on a quiet box.
- **The `compile:forms/2` row already has its JIT-less number** and it is not
  re-measured here: 2.625 B with the JIT against 1.715 B without, a 0.65x gain,
  from the [admission and invalidation run](jit-admission-and-invalidation-2026-08-19.md)
  and reproduced by [the interval record](jit-less-interval-2026-08-19.md).
- **The wall-clock microbenchmark, memory and startup, scheduler scaling,
  distribution, Rust interop boundary and Jiffy tiers are not covered.** They
  were not in this lane's scope. Distribution and Jiffy are counter tiers and
  would extend cleanly with the same harness shape; the scheduler-scaling and
  memory tiers are throughput and residency campaigns and would need their own
  method.
- **The daemon rig's own OTP path is stale.** `scripts/perf-daemon.sh` hardcodes
  `erlang/29.0.1`, which is the retired pin; the current pin is 29.0.5. This
  run resolves the pin through `mise where erlang` instead, so its OTP column is
  against 29.0.5. The difference is small and was measured rather than assumed:
  boot-subtracted, 29.0.5 is 0.26% cheaper on `fib` and 0.72% cheaper on
  `pingpong` than 29.0.1. The stale hardcode is a provenance defect, not a
  numbers defect, and it is carried into the backlog.

## Reproducing

Two release binaries, built from the same tree:

```sh
# the jit and deny arms
cargo build --release -p dreamvm-cli --bin dreamvm
# the nojit arm
cargo build --release -p dreamvm-cli --bin dreamvm --no-default-features \
  --features unsafe-arena,embedded-otp,embedded-elixir,embedded-source,alloc-jemalloc
```

The three harnesses and the reduction script are the `-subsys.sh`,
`-daemon.sh`, `-app.sh` and `-analyse.py` sidecars beside this record. The raw
per-sample censuses, each carrying its own one-minute load average and ISO start
and end timestamps, are `-subsys-samples.tsv`, `-daemon-samples.tsv` and
`-app-samples.tsv` for the verdict sweeps, and `-subsys-colour-samples.tsv` and
`-daemon-colour-samples.tsv` for the quiet-host time sweep. Reduce with
`analyse.py <tier> <census> [arms]`, where `arms` is the comma-separated arm
list the census actually carries: `jit,deny,nojit,otp` for the subsystem and
daemon verdict censuses (the default), `jit,deny,nojit,oracle` for the
application one, and `jit,nojit` for the two colour censuses.

The colour sweep is the same two harnesses with `ARMS="jit nojit"`,
`SKIP_ANSWERS=1` and `ROUNDS=2`, which is how it stays a rerun of the same rows
rather than a second rig.

**No instrumentation was added to the tree.** `DREAM_JIT_HOTNESS` and
`DREAM_JIT_DUMP_DIR` are the existing perf-lab controls, and the harnesses only
invoke the two binaries and the pinned OTP and Elixir.
