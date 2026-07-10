# Timer insertion "blocking" (#57): re-sized -- not blocking, an erl_eval-path artifact

Date: 2026-07-11
Lane: TI (agent-slot-4)
Status: INVESTIGATED. No code fix warranted on the timer surface. Finding
re-sized against measurement; one stale rig comment corrected.

## TL;DR

The filed finding -- "`erlang:start_timer` insertion is BLOCKING-bound,
~15-17us WALL per op while instruction-cheap" -- **does not reproduce as a
blocking cost.** There is no per-op syscall, park re-arm, channel handoff, or
lock on the insertion path. Measured:

- **Zero context switches** across the entire insertion workload on BOTH DREAM
  and OTP (`perf stat` `context-switches:u = 0`). Nothing blocks.
- DREAM's IPC on the probe is **3.1** (higher than OTP's 2.29) -- not
  memory-stall-bound either. Wall time tracks instruction count exactly on both
  the eval and the compiled path.
- The ~15-35x WALL gap the filed probe measured is a property of the **probe
  shape**, not of timers: the probe puts the loop directly in `erl -eval`, which
  runs it through OTP's `erl_eval` AST tree-walker (`erl_eval.beam`). DREAM
  interprets `erl_eval.beam` on top of its own bytecode interpreter -- a
  double-interpretation tax of ~33x that hits **every** raw-expression `-eval`
  micro-probe, timer or not (a bare `[self() || _ <- lists:seq(1,N)]` with no
  timer at all costs ~100K instr/op the same way).
- The **compiled** per-op `start_timer` cost is **2.17x OTP** (~6.8K vs ~3.2K
  instructions/op; wall 115ms vs 51ms at N=200000) -- ordinary DREAM interpreter
  overhead, dominated by generic boxed-term churn (immediate-atoms / term-arena
  territory, tasks #40 / #59), NOT timer-specific work.
- The timer wheel itself (`TimerWheel::start_abs` + its `HashMap` insert +
  ref mint) is **0.72% of the eval-path op** and **~9% of the compiled op**. It
  is a clean, allocation-free-mint, lock-free, in-thread data structure. There
  is nothing on it to make "non-blocking" -- it already is.

The subsystem rig's `timer_churn` row (compiled `subsys_timers:run`) already
reported this honestly at ~3.2x; the "~15-17us blocking" number came from the
ad-hoc `-eval` probe and is an artifact. The rig's `TIMER_N` hold comment,
which attributed the hold to a "blocking-path finding," is corrected in this
change.

## How the filed probe misleads: the `-eval` double-interpretation tax

`erl -noshell -eval "<Expr>"` does NOT compile `<Expr>`. It parses it to an AST
and evaluates it with `erl_eval:exprs/2`, a tree-walking interpreter. A list
comprehension in `-eval` is walked node-by-node by `erl_eval.beam`, and each
element evaluation dispatches through `erl_eval`'s apply machinery. On C BEAM
that erl_eval bytecode runs natively; on DREAM it runs on DREAM's interpreter,
so every erl_eval bytecode op pays DREAM's per-op interpreter cost. The two
overheads compound.

Marginal per-op instruction cost, measured as the slope between N=50000 and
N=200000 (removes all fixed boot / module-load / JIT-warmup cost), for
`erlang:start_timer(300000, self(), ok)`:

| path                        | DREAM        | OTP 29.0.1  | DREAM/OTP |
|-----------------------------|--------------|-------------|-----------|
| `-eval` (erl_eval tree-walk)| ~229,900/op  | ~6,390/op   | ~36x      |
| compiled (tail-recursive)   | ~6,840/op    | ~3,160/op   | ~2.17x    |

- OTP's own erl_eval tax (compiled -> eval) is **2.0x**.
- DREAM's erl_eval tax (compiled -> eval) is **33.6x**.

That ~16x *extra* amplification on the eval path is the real shared cost: the
erl_eval tree-walk executes thousands of small calls / list ops / binding-map
touches per comprehension element, and DREAM's per-op interpreter + boxed-term
overhead is paid on every one of them. It is not timer-specific -- it is the
generic DREAM-interp-under-erl_eval cost, and it inflates any raw-expression
`-eval` benchmark. **Perf probes must call into a compiled fixture (as the
subsys rig does) to measure a subsystem rather than erl_eval.**

## Evidence

All on the current box (32 core, load ~23), DREAM release build, `+S 1`.
OTP is the `mise.toml`-pinned 29.0.1 with `+sbwt none`.

### 1. Counter-based blocking disproof (the verdict rests on counters, not wall)

Per the steward rule (a negative/backwards verdict must be carried by hardware
counters, never wall), the blocking claim is adjudicated on `context-switches`
+ `task-clock:u`, with wall as color only.

`perf stat`, eval probe, N=100000:

```
DREAM  task-clock 1982ms  context-switches 0  instructions 29.56B  cycles 9.51B  (IPC 3.11)  in-BEAM elapsed 1777ms
OTP    task-clock  185ms  context-switches 0  instructions  1.56B  cycles 0.68B  (IPC 2.29)  in-BEAM elapsed   55ms
```

The decisive test is whether the blocking counters **scale with N**. A per-op
blocking cost (syscall that sleeps / park re-arm / futex / channel-handoff wait)
MUST deschedule the thread, which shows as context switches proportional to N.
DREAM eval, N=50000 vs N=200000 (4x the work):

```
             N=50000     N=200000    scaling
task-clock:u  938.5ms     3127.3ms   3.33x  (linear in N after a fixed ~210ms boot component: (3127-210)/(938-210)=4.01x)
context-switches:u   0           0    FLAT AT ZERO
cpu-migrations:u     0           0    FLAT AT ZERO
page-faults:u    39,747      62,306   grows sublinearly (allocation for the accumulating timers/list)
wall (elapsed)  1.19s        3.29s
```

`context-switches:u = 0` at BOTH N, and `task-clock:u` grows exactly linearly
with N (all added cost is USER CPU). The elapsed - task-clock gap is fixed boot
(~170-250ms) that *shrinks* relative to N, not per-op off-CPU time. If each
insertion blocked, context switches would be in the hundreds of thousands and
scale with N; they are zero. The blocking hypothesis (per-op syscall / park
re-arm / channel handoff / contended lock) is falsified on the counters.

Caveat: `strace` is absent on this box and the `raw_syscalls:sys_enter`
tracepoint is not permitted at `perf_event_paranoid = 2`, so a strace-style
syscall census could not be taken. It is not needed for the verdict:
`context-switches` is the stronger signal (a blocking syscall necessarily
deschedules the thread; a non-blocking syscall adds no wall cost), and it is
zero and flat across N.

### 2. perf record (eval probe): the wheel is 0.72%

Top of the flat profile (the comprehension executed through erl_eval):

```
12.84%  Term::clone
11.25%  Dispatcher::run_slot           (interpreter dispatch)
 7.35%  Term::drop
 7.28%  tagged::view
 3.36%  Term::eq
 ...
 0.72%  dreamvm_timer::TimerWheel::start_abs   <-- the actual timer insertion
```

The cost is the generic interpreter running erl_eval + the BIF dispatch +
result-list build. Boxed-term clone/drop/alloc/free churn (`Term::clone` +
`Term::drop` + `boxed_alloc` + `malloc` + `cfree` + `Arc/Rc::drop_slow`) is
~26% of the profile. Timer wheel work is under 1%.

### 3. Compiled path (isolated, tail-recursive, no comprehension / erl_eval)

`timer_probe:insert/2` = `start_timer(300000, Self, ok), insert(N-1, Self)`.

```
DREAM  compiled insert  N=200000  wall 115ms   (~6,840 instr/op slope)
OTP    compiled insert  N=200000  wall  51ms   (~3,160 instr/op slope)   => 2.26x wall, 2.17x instr
```

Wall tracks instructions -- no blocking on the compiled path either. perf record
of the compiled path shows the per-op cost is boxed-term churn (`boxed_alloc`
11.2%, `Arc::drop_slow` 7.2%, `clone_boxed` 3.2%, `Term::clone`/`drop` ~5.5%)
plus the wheel work (`start_abs` 4.8%, `HashMap::insert` + `ErlRef` SipHash
~4.2%). The 2 off-heap detaches (dest pid + `ok` atom) and the returned ref box
are the timer-attributable allocations; all three are boxed only because atoms
and pids are still boxed terms (task #40), not because of anything the wheel
does.

### 4. timer_churn row (compiled fixture, TIMER_N=200000, boot-subtracted)

```
instructions: DREAM 5.308B  OTP 1.406B  ratio 3.78x
cycles:       DREAM 3.174B  OTP 0.896B  ratio 3.54x
```

Cycle ratio ~= instruction ratio: same IPC, pure instruction-count gap. This
is the honest, compiled measure of the timer surface (~3.2-3.8x), consistent
across insert + cancel + drain.

## The wheel is structurally non-blocking by construction

`dreamvm-timer::TimerWheel` (scope doc `docs/crates/dreamvm-timer.md`) is
sans-io: a `BinaryHeap` + `HashMap`, every method `&mut self`, owned
exclusively by the one scheduler thread that arms it. There is no `Mutex` on
the arm/tick path, no tokio, no channel, no timerfd. `fresh_timer_ref` is
allocation-free (`erly_symbols::Ref` is a fixed `[u32; 5]` array, not a heap
Vec). So insertion CANNOT block on a handoff or a lock -- the design precludes
it, and the measurement confirms it. This holds identically in both execution
modes:

- **boot-eval** (`erl -eval`, no-runtime): the wheel is armed inline in the BIF
  on the driver thread; the driver's `_ => continue` arm re-runs `run_one`
  immediately on a plain yield (no sleep on the busy insert path). The idle
  `park_idle` naps only fire on `Drained`, which a busy insert loop never hits.
- **daemon** (under tokio, `+S N`): same `TimerWheel` reached through
  `&mut ProcessTable` on the scheduler thread; same inline in-thread insert.
  The tokio `park_until_next_timer` only runs when the run queue is idle, not
  during a busy insert loop.

Insertion is non-blocking in both. (The boot-eval/daemon split matters for the
socket-trap `10ms` blind-poll finding, a different path; it does not touch timer
insertion.)

## Why TIMER_N cannot grow to 400000 (and it is not blocking)

`subsys_timers:run(N)` arms N timers with `DELAY_MS=300`, then cancels the first
N/2. For the answer to be deterministic, arming N + building the `Refs` list +
`lists:split(N div 2, Refs)` must finish before the earliest-armed timer fires
at +300ms.

```
subsys_timers:run(400000)   DREAM {400000,200000,0}   OTP {400000,200000,200000}
```

At N=400000, DREAM's `Cancelled=0`: arming 400K + building the 400K-ref result
list + the split exceeds 300ms (DREAM's compiled timer+list-build path is
~2.2-2.6x OTP), so the first-half timers fire before `cancel_timer` reaches
them. OTP finishes the prefix well under 300ms, so all 200000 cancels win.

This is the 2.2x compiled instruction-count gap, not blocking (0 context
switches, wall == instructions). It narrows only when the generic boxed-term
churn and interpreter per-op cost narrow (tasks #40 / #59), or with a
DELAY_MS-scaled fixture regen. **TIMER_N stays held at 200000**, where the row
answer-matches OTP deterministically. Verified: at 200000 the row matches; the
rig's hold is correct -- only its *rationale comment* was wrong.

## Breakthrough-watch: the shared mechanism

The costly mechanism here is NOT shared with ports/signals as a handoff (there
is no handoff). What IS shared and worth flagging:

1. **The `erl -eval` / erl_eval double-interpretation tax (~33x on DREAM vs 2x
   on OTP)** inflates every raw-expression `-eval` micro-probe. Any perf number
   taken from a loop written directly in `-eval` (rather than in a compiled
   fixture called from `-eval`) is measuring erl_eval-under-DREAM-interp, not the
   subsystem. The subsys rig is already correct (it calls compiled
   `subsys_X:run`); ad-hoc `-eval` probes in run docs are not. Recommend: size
   subsystems only from compiled fixtures.

2. **Boxed-atom / boxed-pid churn** dominates the compiled per-op cost (2 off-heap
   detaches per `start_timer` for `ok` + `self()`, plus the returned ref box).
   This is the same immediate-atoms (#40) and term-arena (#59) seam that shows up
   on counters, ETF, jiffy, and the process rows. A timer-local fix cannot touch
   it; it lands when atoms/pids become immediate.

## What was NOT done, and why

- **No wheel micro-opt.** Swapping the timer `HashMap`'s SipHash for a fast
  hasher is safe (refs are internally minted, single-tenant per the trust model)
  but worth only ~0.1x on the compiled row and ~nil on the real (eval) workload
  where the wheel is 0.72%. Premature optimization on a non-hot path; left as a
  noted lead if the wheel ever surfaces as a genuine hot spot.
- **No fixture / DELAY_MS change.** The task requires the TIMER_N=200000 answer
  preserved; the fixture is left exactly as is.

## Follow-ups (leads, not owned by this lane)

- The compiled 2.17x is generic interp + boxed-term churn -> tasks #40
  (immediate atoms), #59 (term-building arena). Closing those narrows the timer
  surface and would let TIMER_N grow.
- If a run doc ever needs a per-BIF wall number, it must call a compiled fixture,
  not a raw `-eval` expression, or it measures erl_eval.
- Minor lead: `HashMap<ErlRef, TimerEntry, FxBuildHasher>` in `dreamvm-timer`
  (~0.1x on the timer_churn row). Only if the wheel becomes hot.

## Reproduce

```
DREAM=$HOME/dream-slot-4-disk/release/dreamvm
# eval probe (the filed shape -- measures erl_eval, not timers):
perf stat -e task-clock,context-switches,instructions,cycles -- \
  "$DREAM" erl +S 1 -noshell -eval \
  '_=[erlang:start_timer(300000, self(), ok) || _ <- lists:seq(1, 100000)], halt().'
# compiled probe (measures start_timer): compile timer_probe.erl, then
perf stat -e context-switches,instructions -- \
  "$DREAM" erl +S 1 -noshell -pa <dir> -eval 'timer_probe:run(200000), halt().'
```
