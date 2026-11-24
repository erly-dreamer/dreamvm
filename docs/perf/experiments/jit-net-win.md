# JIT net-win: the blocker to defaulting `unsafe-jit` ON

- **Goal**: `unsafe-jit` is intended to become the DEFAULT once proven a real net
  win across workloads (the feature flag then exists only so safety-conscious
  users can opt OUT). This doc is the measured net-win status + the ONE blocker.
- **Status (CURRENT, read this first)**: the JIT is a large COMPUTE win on
  LEAF-heavy code (parscale 1.64x, robust) but NEUTRAL on recursive compute
  (fib: the JIT compiles only leaves); message-passing was a ~5-7% regression,
  now **~2%** after the **skip-bitmap landed** (see "Part 2 skip bitmap
  LANDED" below). The const-generic `run<const JIT: bool>` split has now
  **LANDED** on top of that (see the next section): it removes the hook code
  from the hot loop ENTIRELY for a process the scheduler deems JIT-useless
  (gen_server-style processes settle on the hook-free monomorphization within
  a few slots), which should zero the ~2% message-passing residual. The
  definitive quiet-box A/B is the orchestrator's. One lever then remains
  before `unsafe-jit` can default on: the recursion deopt cliff (extends the
  compute win to recursive code + is the correctness gate). **The narrative
  below is the day's measure-first trail (a -17% single-run scare -> ~2%
  min-of-3 -> ~5-7% quiet-box -> ~2% after the skip-bitmap); the sections are
  dated, read top-to-bottom for how the number moved and why.**

## Const-generic `run<const JIT: bool>` split LANDED 2026-07-02 (the last net-neutrality lever)

The coarse split is implemented (`perf/jit-const-split`). It removes the leaf-JIT
call hooks from the dispatch hot loop ENTIRELY for a process the scheduler has
decided is JIT-useless, not by cheapening the per-call check (that was the
skip-bitmap) but by running a whole SECOND monomorphization of the loop with the
hook blocks folded to dead code. The `JIT = false` monomorphization's hot loop is
byte-identical to the plain interpreter's (no skip lookup, no hook prelude, no
selection branch).

**Shape.** `Dispatcher::run` is now a thin per-slot PICKER: it calls
`ProcessImpl::jit_pick_slot()` (one branch per slot) and dispatches to
`run_slot::<true>()` or `run_slot::<false>()`. `run_slot<const JIT>` threads `JIT`
down to `dispatch_instr<const JIT>` and the three hook-carrying call ops
(`op_call`, `op_call_only`, `op_call_ext` -> `op_call_ext_user_module_fallback`),
each of which wraps its hook block in `if JIT && ...` (const-false => the whole
`#[cfg(unsafe-jit)]` block is eliminated). The cold-dispatch fallthrough and the
rare unicode redirect call the ops as `::<false>` so the non-`unsafe-jit` build
compiles a SINGLE instantiation of each op (identical codegen to before the
split); `unsafe-jit` off is completely unchanged.

> The two constants quoted below were recalibrated on 2026-08-19 against the
> per-call reduction model that replaced the per-instruction one; they are now 6
> and 128. Pre-Wave-6 crate names below (`dreamvm-interp`, `dreamvm-process`,
> `dreamvm-jit-cranelift`) map onto `dreamvm-core-exec`, `dreamvm-core-actor`,
> and `dreamvm-core-jit` today.

**Discovery heuristic (zero per-call cost).** All processes start `jit_active =
true`. A per-process counter `jit_native_runs` is bumped ONLY in the
`LeafJitOutcome::Ran`/`Yielded` arms (i.e. only when native code actually ran,
off the never-JIT hot path). `jit_pick_slot` runs once per slot at the slot
boundary (where the scheduler has just reset `fcalls`): a JIT-enabled slot that
produced zero native runs increments an idle counter; after
`JIT_IDLE_SLOTS_TO_DISABLE = 3` such slots the process flips to `jit_active =
false` (hook-free monomorphization). A slot with >= 1 native run resets the idle
counter, so a steadily-JIT-running process never demotes. A demoted process
re-arms one trial slot every `JIT_REARM_SLOTS = 64` slots, so a process that later
turns compute-heavy recovers the JIT. The whole heuristic is a single branch per
slot: never anything per instruction or per call.

**Verified the mechanism engages (fixture `dreamvm run` / rig escripts, JIT build,
flip decisions instrumented in a debug build):**
- `gs_pingpong.escript` (gen_server:call loop): the gen_server AND the caller-loop
  process both settle on `jit_active = false` within a few slots and stay there
  (re-arming ~1 slot per 67), so the message-passing spine pays the hook cost on
  ~1.5% of slots instead of every call. This is the ~2% residual's source, gone.
- `parscale` (spawn + `!`/receive workers): the pure message-passing / spawn
  workers all reach `false`. (Their `busy/1` is self-recursion, which the current
  leaf JIT does not compile, so they get zero native runs, exactly the
  demote condition.)
- `fib:fib/1` (self-recursion, JIT-useless: the leaf JIT compiles only leaves):
  demotes to `false`, correctly shedding the hook overhead it used to pay for
  nothing; result still `832040`.
- **No compute-win regression:** `gc_stress:run/2` (a self-tail arithmetic loop
  the Tier-2 JIT runs natively via the `Yielded` path) at 10M iterations produced
  ZERO demotions: it stays JIT-enabled the whole run, because every slot has a
  native run. Result `377250` (the oracle anchor). So the split disables the JIT
  only where it was already useless.

**Binary size: 0-byte delta.** Release `dreamvm` (`--features unsafe-jit`) is
byte-identical with and without the split (88,949,576 bytes; both builds recompiled
`dreamvm-interp`). The `JIT = false` loop is the interp-equivalent codegen and the
`JIT = true` loop equals the pre-split loop, and LLVM/linker fold the rest; the
feared "two monomorphizations of a huge loop" cost did not materialize. Well under
the 20% reconsider-granularity threshold, so the whole-loop split (not the
call-cluster fallback) is kept.

**Validation:** `dreamvm-interp` 428/0 (`unsafe-jit`) + plain green;
`dreamvm-jit-cranelift` differential 80/0 (`unsafe-jit`); `dreamvm-sched` 566/0;
`just gate` (fmt + clippy `-D warnings` both feature states + check-layers) clean.
The definitive quiet-box A/B that confirms the residual is actually zeroed is the
orchestrator's job (shared box); this section records the mechanism + engagement
evidence, not a perf verdict.

**Possible refinement (not done, fixed `M` per the design):** a permanently
message-passing process re-arms ~1/67 slots forever; exponential backoff on
`JIT_REARM_SLOTS` after a failed trial would drive that toward zero while keeping
fast first-recovery. Left as a papercut. Fixed `M = 64` is the specified design
and the residual trial exposure is already ~1.5% of slots.

## QUIET-BOX A/B 2026-07-02 (definitive: box had headroom; corrects the "~2% noise" read)

A rigorous 7-round min+median A/B on a QUIET box (both binaries include arc-A) settles it:
the message-passing regression is REAL and consistent, NOT noise.

| workload | interp (min/med) | unsafe-jit (min/med) | verdict |
|---|---|---|---|
| parscale +S1 (compute) | 4526 / 4680 | **2753 / 2793** | **1.64x FASTER (robust)** |
| pingpong 400K | 1683 / 1696 | 1803 / 1839 | **~7% SLOWER (consistent)** |
| gen_server:call 300K | 3549 / 3743 | 3722 / 3851 | **~5% SLOWER (consistent)** |

**The earlier "~2% noise, may already be net-positive" read was WRONG.** It came from a
min-of-3 on a saturated box that caught a lucky JIT run. On a quiet box with 7 rounds the
JIT is a CLEAR ~5-7% LOSS on message-passing (the app-latency exit-criterion class) and a
CLEAR 1.64x WIN on compute. So `unsafe-jit` is NOT a uniform net win: it CANNOT default on
without eliminating the per-call hook overhead on message-passing (the distributed
dispatch-loop cost below), or a per-workload policy that only engages the JIT for
compute-heavy processes. This is the settled default-on blocker.

## (superseded) The A/B: single-run (NOISY) vs min-of-3 (this box is saturated)

| workload | interp | unsafe-jit | single-run verdict | **min-of-3 verdict** |
|---|---|---|---|---|
| parscale +S1 (compute) | 4619 ms | **2829 ms** | 1.56x faster | **1.63x FASTER (robust)** |
| pingpong 400K (bare send/recv) | 1721 ms | 1833 ms | -8% | **-6% (small)** |
| gen_server:call 300K (app class) | 3652 ms | 3722 ms | **-17%** | **-2% (NOISE, not -17%)** |

**The single-run gen_server -17% was saturated-box noise.** Min-of-3 (take the best
of 3 runs: the run that caught the box at its quietest, least contaminated by
contention) puts interp 3652 vs unsafe-jit 3722 = ~2%. So the message-passing cost
is SMALL, the compute win is LARGE and robust, and the JIT may already be a net
positive on any workload with meaningful compute. **This must be settled on a QUIET
host.** On a saturated box even min-of-3 has ~3% jitter, so the true message-
passing delta (is it +2%? 0%? -4%?) is unresolvable here. That A/B, not more
optimization, is the gate to the default-on decision.

## Runtime cold-hook gate: IMPLEMENTED, A/B'd, DISPROVED 2026-07-02

Hypothesis: a per-process `jit_hook_enabled` bool, flipped false for a process that
never compiles a leaf, would keep the hook block cold for message-passing. Built it
(ProcessImpl fields + `jit_gate_tick` piggybacking the undecided budget, no per-call
counter; the 3 call opcodes gated). Correct (jit-cranelift 23/0, interp-unsafe-jit
45/0, gen_server + parscale results correct). But instrumenting the disable branch
showed **it NEVER FIRES for gen_server**: the process's `jit_ever_compiled` is true,
since gen_server's OTP call graph DOES compile at least one leaf, so a binary
"disable-iff-nothing-compiled" trigger is defeated by ANY single compiled leaf. Real
workloads are MIXED (message-passing + a few hot compute leaves), so this design is
inert on them. A ratio-based trigger (compiles-per-call low) would need per-call
counting (the exact cost being removed). Branch discarded. Combined with the min-
of-3 finding (the regression is ~2%, not 17%), the gate was also solving a much
smaller problem than the noisy first run implied. **Lesson: measure-first killed a
4th wrong hypothesis this session (after arc-A-tuple, which(), the local skip
bitmap); the fix was chasing a noise artifact.**

## Root cause (profiled): the per-local-call hook overhead in the dispatch loop

`perf` of the JIT binary on gen_server is nearly IDENTICAL to the interpreter's
(same top symbols: `Dispatcher::run`, `run_one`, `Term` clone/drop, `from_iter`).
There is NO distinct hot JIT function, so the regression is DISTRIBUTED through
the dispatch loop: every `op_call`/`op_call_only` runs, under `cfg(unsafe-jit)`:

    if !leaf_jit_skip_local(&self.cur_module, target_ip) { ... hook ... }

and `leaf_jit_skip_local` is a **thread-local access + `RefCell::borrow` + a
`HashSet<(usize,usize)>` FxHash lookup, PER LOCAL CALL** (`interp/src/lib.rs:9072`).
Even for a callsite already marked `InterpreterOnly` (the whole message-passing
call graph after ~8 warmup calls), that check runs every call, and the extra
`cfg(unsafe-jit)` branches bloat the hot dispatch path (worse I-cache). The
interpreter build compiles all of it out, so it pays nothing. On call-heavy code
(gen_server drives many local calls per `gen_server:call`) that per-call check IS
the 8-17%.

## Fix part 1 LANDED 2026-07-02: the call_ext path had NO skip cache

`op_call_ext`'s JIT attempt (`interp/src/lib.rs:16512`) invoked the hook on EVERY
`call_ext` (the module_table lookup + `Arc::clone` + `try_call`, atom-hashing
`is_interpreter_only`), and its `InterpreterOnly` arm did `{}` (never marked the
callsite skip), unlike the local `call` path. Since gen_server:call is
`call_ext`-heavy (`gen_server:call` -> `gen:call` -> ...), all interpreter-only,
this was a big slice of the message-passing regression. Fix: guard the ext JIT
attempt with the same `leaf_jit_skip_local((cur_module, callsite_ip))` check the
local path uses, and MARK on `InterpreterOnly`. Behaviour-preserving (a skipped
callsite just runs the interpreter). **gen_server:call 4105 -> 3910ms (~5%)**;
parscale compute win held (2862ms); pingpong unchanged (few call_ext). JIT
differential (23) + interp-unsafe-jit (45) green.

Still +11% vs interp on gen_server: fix part 2 (below) is the remaining piece.

## Fix part 2 REJECTED by profiling 2026-07-02: the local hook is only ~1.15%

> **CORRECTED 2026-07-02 (see "Part 2 skip bitmap LANDED" below):** this
> rejection measured the wrong thing. The ~1.15% was the hook BODY (only reached
> on a non-skipped call); the per-call skip-CHECK (every call) was the real
> distributed cost. The bitmap landed and recovered ~2-3% on message-passing.


Frame-pointer `perf` of the ext-skip JIT binary on gen_server: `try_jit_local_leaf`
-> `try_call` is only **~1.15%** of CPU. So making the LOCAL skip check a single
array load (the per-module bitmap below) would save ~1% for a 43-`DreamModule`-site
IR change. NOT worth it. Measure-first killed this the same way it killed the
arc-A-tuple and which() misattributions. The remaining message-passing regression
(~8-11% vs interp) is DISTRIBUTED dispatch-loop bloat: the `cfg(unsafe-jit)` hook
code lives IN the hot `op_call`/`op_call_only`/`op_call_ext*` loop, so the whole
loop is compiled larger (more branches, worse I-cache) even when every callsite is
interpreter-only. There is no single hot symbol to shrink.

## The REAL fix: keep the hook block COLD for JIT-useless processes

The lever is not cheapening the per-call check: it is not running the hook block
at all for a process that never compiles anything. A per-process (or per-Dispatcher)
`jit_maybe_useful: bool`, checked FIRST in the call opcodes
(`if self.jit_maybe_useful && !skip { hook }`): a pure message-passing process
(gen_server: nothing ever compiles) flips it false after a warmup budget of
calls-with-zero-compiles, and LLVM can then keep the entire hook block off the hot
path (one predictable-false bool). A compute process (something compiled) keeps it
true. **Key implementation constraint: do NOT add a per-call counter to decide the
flip: that reintroduces the exact per-call cost we are removing.** Piggyback the
re-evaluation on the EXISTING reduction accounting (`self.process.fcalls`, already
decremented per call for free): at a reduction-yield boundary (already a control
point, ~every 4000 reductions), check a cheap per-process `jit_ever_compiled: bool`;
if the process has burned a reduction budget with `jit_ever_compiled == false`, set
`jit_hook_enabled = false`. A compute process sets `jit_ever_compiled` on its first
`Ran`, so it never flips. Optional re-arm (a gen_server that later runs compute):
re-enable every M reductions, also free (reduction-boundary, no per-call cost).
Fields: `jit_hook_enabled` + `jit_ever_compiled` on the Process (dreamvm-process).
This is a dispatch-loop + per-process change: codegen-sensitive (the C12-C16 lesson)
and needs a QUIET host for a reliable A/B (this box is saturated, absolute numbers
are noise, only the interp-vs-jit delta on the same box is meaningful, and a codegen
perturbation is easy to miss under that noise). That is the concrete next task for
net-neutrality, deliberately NOT rushed on a saturated box.

## Part 2 skip bitmap LANDED 2026-07-02 (Option A): ~2-3% recovered

Option A shipped (`perf(jit)` commit). Per-module `OnceLock<Arc<[AtomicBool]>>`
on `DreamModule`, `jit_skip_get(ip)` = one relaxed atomic load, `jit_skip_mark(ip)`
lazily allocates one bit per instruction and sets it on `InterpreterOnly`.
Replaces the thread-local `RefCell<HashSet<(module_ptr, ip), FxHash>>` probed on
every `op_call`/`op_call_only`/`op_call_ext`. The field is plain data on the IR
(no JIT-crate dep); the monotone skip decision makes `Relaxed` sufficient.

**Measured (quiet box, `ping_pong_bench`, 13-round interleaved min+median,
JIT-old-thread-local vs JIT-new-bitmap):** old min 1557ms / median 1600ms; new
min 1528ms / median 1549ms: **~2% min, ~3% median**, narrowing the gap to the
interp floor (min 1486ms). This CONTRADICTS the earlier "part 2 REJECTED ~1.15%"
read: that `perf` sample measured the hook BODY (`try_jit_local_leaf`->`try_call`,
only reached on a NON-skipped call), NOT the per-call skip-CHECK that runs on
EVERY call. The check (thread-local + `RefCell::borrow` + `FxHash`) was the
distributed cost; a single atomic load recovers it. The layering worry (JIT
knowledge on `DreamModule`) resolved by making `jit_skip` a neutral
per-instruction bit array with no JIT-crate types.

### `#[cold]` outlining of the hook helpers: TRIED, net-neutral, NOT kept (2026-07-02)

Follow-on hypothesis: with the skip-bitmap guard now short-circuiting the call
after warmup, marking `try_jit_local_leaf` / `try_jit_ext_leaf`
`#[cold] #[inline(never)]` would pull their bodies out of the hot dispatch loop
(smaller loop -> better I-cache) and cut the residual distributed-bloat regression.
Built + measured (`ping_pong_bench`, three interleaved batches of 13/15/21 rounds
vs the no-cold merged binary, interp floor as noise reference). Result: **a wash**,
with min deltas +33 / -3 / +1 ms, median deltas +19 / -17 / +9 ms across the three
batches (batches disagree in direction; magnitudes ride the ~1550ms noise floor).
No reliable win, so REVERTED (measure-first: don't carry an unproven codegen hint;
LLVM likely already outlines a once-called helper of this size). The residual
message-passing gap after the skip-bitmap is now ~1-1.5% vs interp, close to
net-neutral, and small enough that the remaining lever is the coarse-grained
const-generic `run<const JIT: bool>` split (a whole hook-free monomorphization),
not per-call codegen nudges.

The runtime `jit_maybe_useful` bool that would remove the hook ENTIRELY for
JIT-useless processes was DISPROVED (see the "Runtime cold-hook gate" section,
the binary "nothing compiled" trigger never fires on mixed workloads that compile
even one leaf). With that path and the `#[cold]` nudge both exhausted, the only
remaining net-neutrality lever is the coarse const-generic `run<const JIT: bool>`
split: two whole dispatch monomorphizations, the `JIT=false` one byte-identical to
the interp build's hot loop, chosen at a scheduler/process boundary. Bigger, and
it still faces the discovery problem (which processes run `JIT=false`), but it is
the only structural way to reach ZERO residual on message-passing.

### (superseded design notes) the two options considered

The skip determination is permanent per `(module, callee-entry-ip)`. Replace the
per-call thread-local+RefCell+hash with an O(1), no-hash, no-thread-local read:

- **Option A (fastest, layering cost): a per-module IP-indexed skip bitmap.**
  `Box<[AtomicBool]>` sized to the instruction count, `jit_skip[ip].load(Relaxed)`
  to check, `.store(true)` on `InterpreterOnly`. But putting it ON `DreamModule`
  (dreamvm-ir, a foundation crate) leaks JIT knowledge into the IR (layering) and
  costs memory in non-JIT builds, so use a `OnceLock<Box<[AtomicBool]>>` lazily
  allocated on first skip (empty/untouched in non-JIT builds, since the alloc site
  is `cfg(unsafe-jit)`), OR keep it out of the IR via option B.
- **Option B (layering-clean): cache the current module's skip bitmap pointer on
  the Dispatcher.** Keep a thread-local `HashMap<module_ptr, Box<[AtomicBool]>>`
  but have the Dispatcher cache `cur_module_skip: Option<*const [AtomicBool]>`,
  refreshed only when `cur_module` changes (rare, cross-module calls). Then the
  per-call check is a cached-pointer + array index: no thread-local, no hash.
  This keeps the JIT state out of dreamvm-ir.

Either turns the per-call check from (thread-local + RefCell + FxHash) into a
single array load. Expected: the JIT goes win-or-neutral on message-passing while
keeping the compute win -> it can default on.

## Validation (codegen-sensitive: the C12-C16 lesson)

The dispatch loop is codegen-fragile: measure on a QUIET host with long runs (the
`instruction-shrink` A/B lesson), both the compute win (parscale) AND the
message-passing regression (pingpong, gs_pingpong) must be checked, plus the
interpreter build must be UNCHANGED (the `cfg(unsafe-jit)` code compiles out).
Then the full `unsafe-jit` differential + workspace.

## Current snapshot 2026-07-02 (post skip-bitmap, JIT vs interp, fresh main binaries)

`dreamvm run` fixture A/B, 9-round interleaved min+median, quiet box:

| workload            | interp min/med | jit min/med | read                          |
|---------------------|----------------|-------------|-------------------------------|
| `fib:fib/1 35`      | 2557 / 2680    | 2581 / 2646 | **NEUTRAL**: fib is self-recursive, JIT compiles only LEAVES, so fib runs in the interpreter (recursion cliff) |
| `ping_pong_bench 150k` | 1492 / 1530 | 1524 / 1564 | **~2% slower**: residual message-passing gap (down from 5-7% pre-skip-bitmap) |

The compute WIN (1.64x, robust) is on `parscale`: a LEAF-heavy compute workload
(`busy/1` tight-loop leaves the JIT compiles). fib gets nothing because its hot
function IS the recursion. **Strategic takeaway:** with leaf-only compilation the
JIT wins only on leaf-heavy compute and is neutral on RECURSIVE compute, which is
most real Erlang. So the recursion deopt cliff (`jit-recursion-deopt.md`) is not a
"nice to have": it is what turns the JIT from "wins on a narrow leaf-heavy slice"
into "wins on compute generally." The skip-bitmap got message-passing to
near-neutral; the recursion cliff is the compute unlock.

## Batch snapshot 2026-07-02 evening (recursion + const-split MERGED, 4-binary A/B)

`scripts/perf-ab-interleaved.sh`, quiet box, pre-batch (`base-*`) vs post-batch
(`new-*`) release binaries, median ms:

| workload | base-interp | base-jit | new-interp | new-jit | read |
|---|---|---|---|---|---|
| `fib:fib/1 32` (dreamvm run) | 632 | 657 | 626 | **418** | **RECURSION CLIFF CLOSED for self-recursion: 1.57x vs base-jit, 1.50x vs interp** (was NEUTRAL) |
| `pingpong.escript 400K` | 2229 | 2437 | 2196 | 2369 | gap to interp 9.3% -> **7.9%**: const-split narrows, does NOT zero |
| `gs_pingpong.escript 300K` | 4272 | 4512 | 4284 | 4459 | gap 5.6% -> **4.1%**: same pattern |
| `gc_stress:run/2 20M` | -- | 448 | -- | 440 | Tier-2 loop HOLDS |
| `parscale 16 3 400K` | -- | 793 | 853 (new) | 786 | compute HOLDS |

**The const-split verdict (honest):** the mechanism is real and verified (the
density flip demotes message-passing processes within a few slots, compute
processes never demote, recursion unwinds count as native activity, binary size
delta 0), and it recovered only a SLICE of the escript-rig gap. The residual
~4-8% on the escript msg-passing rigs is therefore NOT (only) the per-call hook
code the split removes. Open suspects, in order: (a) whole-binary layout: the
unsafe-jit build is 89MB vs 83MB, and escript-driven runs touch far more of the
VM than the dispatch loop; (b) `cfg(unsafe-jit)` code OUTSIDE the split
(try_jit helpers, the hook thread-local init, sched-side paths); (c) the
earlier "~2% residual" was measured on the `ping_pong_bench` FIXTURE via
`dreamvm run`, the escript rig has always shown the larger figure (the
definitive 7-round table above: 7.1%), so rig choice explains part of the
apparent gap. NEXT on this lever: frame-pointer `perf` diff of new-jit vs
new-interp on `pingpong.escript` (attribution first, no more mechanism
guesses); note a JIT=false process's dispatch loop is now PROVEN byte-identical
code, so any remaining delta must attribute OUTSIDE it.

## Bigger picture

Two things must both hold before `unsafe-jit` defaults on: (1) this net-win fix
(win-or-neutral everywhere: skip-bitmap + const-split landed; the remaining
msg-passing residual on the escript rigs needs perf attribution, see the batch
snapshot), and (2) the JIT's correctness cliff closed for the safe subset it
compiles: the recursion deopt side-table HAS now landed for non-tail
SELF-recursion with the full 4-part gate (differential incl. deep-raise
stacktraces, fairness, GC-survival under the moving collector, live-hook
regression), and it delivered the compute unlock (fib 1.5x, was neutral).
Remaining before default-on: the residual attribution above, mutual/general
recursion (increment 2), and the Tier-2 Y-operand inline load that widens the
recursion win. This doc is (1)'s scope; the A/B rig is the three escripts in
`scripts/perf-rigs/` plus the `dreamvm run` fixture A/B above.

## Residual attribution round 1 (2026-07-02, frame-pointer perf on pingpong.escript)

Profiled `dreamvm-fp-interp` vs `dreamvm-fp-jit` (both rebuilt with
`RUSTFLAGS=-Cforce-frame-pointers=yes`, gap reproduces at ~6.8%:
2228 vs 2380ms median). Findings:

1. **The dispatch loop is EXONERATED: the const-split did its job.** The
   dispatcher symbol is equal-or-cheaper in the JIT build (`run_slot` 4.83%
   interp vs `run` 3.42% jit). The per-call hook theory is dead.
2. **The whole delta sits on `dreamvm_sched::run_one`: 12.12% -> 15.79%
   self-time** (scheduler code with ZERO `cfg(unsafe-jit)` in the crate).
3. **ProcessImpl-layout hypothesis REFUTED by a probe build** (the four
   per-process jit fields made unconditional in an otherwise-plain build):
   wall 2227ms == interp 2231ms, `run_one` 12.56% == 12.12%. The fields are
   free; do NOT spend time repacking them.
4. Remaining hypothesis: **inlining/symbol-accounting differences**.
   `run_one` inlines monomorphized interp code, and the cluster sum
   (run_one + dispatcher entry) moves 16.95% -> 19.21%, so the extra time is
   inside what the compiler chose to inline differently under the feature
   (plausibly the `run_slot::<false>` instantiation being inlined into the
   caller, plus second-order code-layout effects in a binary that also
   carries cranelift). NEXT: `perf report --inline` / `perf annotate` diff of
   `run_one` between the two FP binaries: instruction-level, not
   symbol-level. The FP-build recipe + rig is now canonical: rebuild with
   frame pointers, `perf record -e task-clock:u -g --call-graph fp` on
   `pingpong.escript 400000`.

Also visible in both profiles (feeding existing queue items, not this lever):
the `try_fold`/`from_iter` pair ~9% each (residual per-slot drains), vdso
`clock_gettime` ~3.2-3.6% + `get_system_monitor_snapshot` ~0.9% (the per-slot
timestamp/observability reads the historical `observability-active-hooks` note
flagged), and `ProcessTable::get`/`get_mut` ~8% combined (the RunningSlot
slot-join lever).

## Residual attribution round 2 + FIX (2026-07-02): the speculative X-bank growth

Rebuilt both FP binaries with `CARGO_PROFILE_RELEASE_DEBUG=1` and used
`perf report --inline`: the JIT build's extra `run_one` self-time decomposed
into an inlined `Vec` extend over `&mut Term` + `write<&mut Term>` (~4pp): the
per-slot GC ROOTSET build (`roots.extend(x_regs[..x_root_extent])`,
run_loop ~1892), which under the C4 flip roots the FULL allocated X bank.

Root cause: `try_jit_local_leaf`/`try_jit_ext_leaf` called
`grow_x_regs_for_jit()` in the PRELUDE (before knowing whether anything
would run natively), permanently widening every hook-touched process's bank
to 1024 slots. A pure message-passing process (never compiles anything) paid
a 16-64x wider rootset walk EVERY SLOT, forever. This was the residual the
const-split could not remove: it was never dispatch-loop code.

FIX: `LeafJitHook::try_call` now takes `&mut Vec<Term>` and the HOOK grows
the bank lazily, only once a code_ptr resolved (native code will actually
run), covering both the recursion-burst and leaf branches. Measured
(quiet box, interleaved): pingpong.escript 400K JIT 2372 -> 2268ms median,
**gap to interp now 3.2%** (was 9.3% this morning pre-batch, ~8% pre-fix);
gs_pingpong 4519 -> 4485; fib(32) HOLDS (269 vs 267 median over 11 rounds,
an initial 5-round read said -10%, which more rounds exposed as box drift:
the interleaved-drift lesson again). Suites: jit-cranelift unsafe 6/0,
interp unsafe + default 0 FAILED, gate clean.

Remaining gap ~3%: next candidate is the same-shape y_stack/pdict rootset
walk deltas and the not-yet-attributed tail; re-profile after this lands if
the default-on bar demands it. ALSO NOTE for the queue: native-running
processes keep 1024-wide banks forever. A shrink-on-demote could reclaim
that for processes the density flip turns off, if their rootset cost shows.

## Default-on readiness assessment (2026-07-02, end of session)

The decision inputs are now all measured; recording the assessment so the flip
is a decision, not a re-investigation.

**GREEN (all conditions met):**
- Correctness for the compiled subset: the recursion 4-part gate, the Trim
  admission fix, pdict admission, the deopt backstop: unit + differential +
  moving-collector suites all green.
- **The REAL serving path runs green under `unsafe-jit`** (this session, the
  full gated acceptance battery on the JIT binary: cluster 11/11,
  liveview_deep_wire 9/9, channels/liveview_wire/phoenix_features 2/2, http2,
  live_dashboard, multi_peer_remote_monitor: 0 FAILED).
- Compute: 1.64x leaf-parallel (parscale), 2.56x recursion (fib), 6x Tier-2
  loops (gc_stress): large and robust.

**THE ONE REMAINING BLOCKER: pure message-passing still pays 3-5%**
(pingpong.escript ~3.2%, gs_pingpong ~4-5% vs the interp build) after the
skip-bitmap, the const-split, and the lazy X-grow fix each removed their
slice. Real applications mix compute into the basket (where the JIT wins
multiples), but the documented bar is win-or-neutral EVERYWHERE, and a pure
router/broker node is a legitimate BEAM workload that would regress a few
percent on flip.

**RESOLVED same session: attribution round 3 ran and the DECISION IS TAKEN
(ADR 0024, default-on).** Round 3 (debug-info FP rebuilds at current main):
the two profiles are SHAPE-IDENTICAL (run_one and the dispatcher are LOWER
in the JIT build), and total task-clock differs by +1.9% with no attributable
symbol. The residual is uniform binary-carrying cost (icache/layout for the
Cranelift code), not any code path. With that characterization the
"win-or-neutral everywhere" bar reduces to "is a ~2-3% uniform carrying cost
on the purest messaging microbench disqualifying when the gate basket wins
multiples." It is not; the pure-broker shape has the opt-out. `unsafe-jit`
is DEFAULT-ON as of ADR 0024 (evidence chain there). The paragraph below is
the pre-round-3 state, kept as the trail.

(superseded by the above) **Decision: NOT yet. One more attribution round
first.** The next slice has a concrete starting point: round 2's method
(debug-info FP builds + `perf report --inline` on the two rigs) applied to
what remains: candidates are the y_stack/pdict legs of the same per-slot
rootset walk the X-bank fix just shrank, and the `try_jit_*` prelude that
still runs on NON-skip-marked cold call sites during warmup. If round 3
closes the gap to ~1%, flip; if it attributes to something structural,
decide with that evidence. Mutual recursion (increment 2) is NOT a blocker:
an uncompiled function is an interpreted function, which is always correct.
