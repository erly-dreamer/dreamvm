# JIT net-win -- the blocker to defaulting `unsafe-jit` ON

- **Goal**: `unsafe-jit` is intended to become the DEFAULT once proven a real net
  win across workloads (the feature flag then exists only so safety-conscious
  users can opt OUT). This doc is the measured net-win status + the ONE blocker.
- **Status (CURRENT, read this first)**: the JIT is a large COMPUTE win on
  LEAF-heavy code (parscale 1.64x, robust) but NEUTRAL on recursive compute (fib --
  the JIT compiles only leaves); message-passing was a ~5-7% regression, now **~2%**
  after the **skip-bitmap landed** (see "Part 2 skip bitmap LANDED" below). Two
  levers remain before `unsafe-jit` can default on: (1) the recursion deopt cliff
  (extends the compute win to recursive code + is the correctness gate), and (2) the
  const-generic `run<const JIT: bool>` split to zero the ~2% residual (the `#[cold]`
  nudge and the runtime cold-hook gate are both exhausted). **The narrative below is
  the day's measure-first trail (a -17% single-run scare -> ~2% min-of-3 -> ~5-7%
  quiet-box -> ~2% after the skip-bitmap); the sections are dated, read top-to-bottom
  for how the number moved and why.**

## QUIET-BOX A/B 2026-07-02 (definitive -- box had headroom; corrects the "~2% noise" read)

A rigorous 7-round min+median A/B on a QUIET box (both binaries include arc-A) settles it:
the message-passing regression is REAL and consistent, NOT noise.

| workload | interp (min/med) | unsafe-jit (min/med) | verdict |
|---|---|---|---|
| parscale +S1 (compute) | 4526 / 4680 | **2753 / 2793** | **1.64x FASTER (robust)** |
| pingpong 400K | 1683 / 1696 | 1803 / 1839 | **~7% SLOWER (consistent)** |
| gen_server:call 300K | 3549 / 3743 | 3722 / 3851 | **~5% SLOWER (consistent)** |

**The earlier "~2% noise, may already be net-positive" read was WRONG** -- it came from a
min-of-3 on a saturated box that caught a lucky JIT run. On a quiet box with 7 rounds the
JIT is a CLEAR ~5-7% LOSS on message-passing (the app-latency exit-criterion class) and a
CLEAR 1.64x WIN on compute. So `unsafe-jit` is NOT a uniform net win: it CANNOT default on
without eliminating the per-call hook overhead on message-passing (the distributed
dispatch-loop cost below) -- or a per-workload policy that only engages the JIT for
compute-heavy processes. This is the settled default-on blocker.

## (superseded) The A/B -- single-run (NOISY) vs min-of-3 (this box is saturated)

| workload | interp | unsafe-jit | single-run verdict | **min-of-3 verdict** |
|---|---|---|---|---|
| parscale +S1 (compute) | 4619 ms | **2829 ms** | 1.56x faster | **1.63x FASTER (robust)** |
| pingpong 400K (bare send/recv) | 1721 ms | 1833 ms | -8% | **-6% (small)** |
| gen_server:call 300K (app class) | 3652 ms | 3722 ms | **-17%** | **-2% (NOISE, not -17%)** |

**The single-run gen_server -17% was saturated-box noise.** Min-of-3 (take the best
of 3 runs -- the run that caught the box at its quietest, least contaminated by
contention) puts interp 3652 vs unsafe-jit 3722 = ~2%. So the message-passing cost
is SMALL, the compute win is LARGE and robust, and the JIT may already be a net
positive on any workload with meaningful compute. **This must be settled on a QUIET
host** -- on a saturated box even min-of-3 has ~3% jitter, so the true message-
passing delta (is it +2%? 0%? -4%?) is unresolvable here. That A/B, not more
optimization, is the gate to the default-on decision.

## Runtime cold-hook gate: IMPLEMENTED, A/B'd, DISPROVED 2026-07-02

Hypothesis: a per-process `jit_hook_enabled` bool, flipped false for a process that
never compiles a leaf, would keep the hook block cold for message-passing. Built it
(ProcessImpl fields + `jit_gate_tick` piggybacking the undecided budget, no per-call
counter; the 3 call opcodes gated). Correct (jit-cranelift 23/0, interp-unsafe-jit
45/0, gen_server + parscale results correct). But instrumenting the disable branch
showed **it NEVER FIRES for gen_server**: the process's `jit_ever_compiled` is true
-- gen_server's OTP call graph DOES compile at least one leaf, so a binary
"disable-iff-nothing-compiled" trigger is defeated by ANY single compiled leaf. Real
workloads are MIXED (message-passing + a few hot compute leaves), so this design is
inert on them. A ratio-based trigger (compiles-per-call low) would need per-call
counting -- the exact cost being removed. Branch discarded. Combined with the min-
of-3 finding (the regression is ~2%, not 17%), the gate was also solving a much
smaller problem than the noisy first run implied. **Lesson: measure-first killed a
4th wrong hypothesis this session (after arc-A-tuple, which(), the local skip
bitmap); the fix was chasing a noise artifact.**

## Root cause (profiled): the per-local-call hook overhead in the dispatch loop

`perf` of the JIT binary on gen_server is nearly IDENTICAL to the interpreter's
(same top symbols: `Dispatcher::run`, `run_one`, `Term` clone/drop, `from_iter`).
There is NO distinct hot JIT function -- so the regression is DISTRIBUTED through
the dispatch loop: every `op_call`/`op_call_only` runs, under `cfg(unsafe-jit)`:

    if !leaf_jit_skip_local(&self.cur_module, target_ip) { ... hook ... }

and `leaf_jit_skip_local` is a **thread-local access + `RefCell::borrow` + a
`HashSet<(usize,usize)>` FxHash lookup, PER LOCAL CALL** (`interp/src/lib.rs:9072`).
Even for a callsite already marked `InterpreterOnly` (the whole message-passing
call graph after ~8 warmup calls), that check runs every call -- and the extra
`cfg(unsafe-jit)` branches bloat the hot dispatch path (worse I-cache). The
interpreter build compiles all of it out, so it pays nothing. On call-heavy code
(gen_server drives many local calls per `gen_server:call`) that per-call check IS
the 8-17%.

## Fix part 1 LANDED 2026-07-02: the call_ext path had NO skip cache

`op_call_ext`'s JIT attempt (`interp/src/lib.rs:16512`) invoked the hook on EVERY
`call_ext` -- the module_table lookup + `Arc::clone` + `try_call` (atom-hashing
`is_interpreter_only`) -- and its `InterpreterOnly` arm did `{}` (never marked the
callsite skip), unlike the local `call` path. Since gen_server:call is
`call_ext`-heavy (`gen_server:call` -> `gen:call` -> ...), all interpreter-only,
this was a big slice of the message-passing regression. Fix: guard the ext JIT
attempt with the same `leaf_jit_skip_local((cur_module, callsite_ip))` check the
local path uses, and MARK on `InterpreterOnly`. Behaviour-preserving (a skipped
callsite just runs the interpreter). **gen_server:call 4105 -> 3910ms (~5%)**;
parscale compute win held (2862ms); pingpong unchanged (few call_ext). JIT
differential (23) + interp-unsafe-jit (45) green.

Still +11% vs interp on gen_server -- fix part 2 (below) is the remaining piece.

## Fix part 2 REJECTED by profiling 2026-07-02: the local hook is only ~1.15%

> **CORRECTED 2026-07-02 (see "Part 2 skip bitmap LANDED" below):** this
> rejection measured the wrong thing. The ~1.15% was the hook BODY (only reached
> on a non-skipped call); the per-call skip-CHECK (every call) was the real
> distributed cost. The bitmap landed and recovered ~2-3% on message-passing.


Frame-pointer `perf` of the ext-skip JIT binary on gen_server: `try_jit_local_leaf`
-> `try_call` is only **~1.15%** of CPU. So making the LOCAL skip check a single
array load (the per-module bitmap below) would save ~1% for a 43-`DreamModule`-site
IR change -- NOT worth it. Measure-first killed this the same way it killed the
arc-A-tuple and which() misattributions. The remaining message-passing regression
(~8-11% vs interp) is DISTRIBUTED dispatch-loop bloat: the `cfg(unsafe-jit)` hook
code lives IN the hot `op_call`/`op_call_only`/`op_call_ext*` loop, so the whole
loop is compiled larger (more branches, worse I-cache) even when every callsite is
interpreter-only. There is no single hot symbol to shrink.

## The REAL fix: keep the hook block COLD for JIT-useless processes

The lever is not cheapening the per-call check -- it is not running the hook block
at all for a process that never compiles anything. A per-process (or per-Dispatcher)
`jit_maybe_useful: bool`, checked FIRST in the call opcodes
(`if self.jit_maybe_useful && !skip { hook }`): a pure message-passing process
(gen_server -- nothing ever compiles) flips it false after a warmup budget of
calls-with-zero-compiles, and LLVM can then keep the entire hook block off the hot
path (one predictable-false bool). A compute process (something compiled) keeps it
true. **Key implementation constraint: do NOT add a per-call counter to decide the
flip -- that reintroduces the exact per-call cost we are removing.** Piggyback the
re-evaluation on the EXISTING reduction accounting (`self.process.fcalls`, already
decremented per call for free): at a reduction-yield boundary (already a control
point, ~every 4000 reductions), check a cheap per-process `jit_ever_compiled: bool`;
if the process has burned a reduction budget with `jit_ever_compiled == false`, set
`jit_hook_enabled = false`. A compute process sets `jit_ever_compiled` on its first
`Ran`, so it never flips. Optional re-arm (a gen_server that later runs compute):
re-enable every M reductions -- also free (reduction-boundary, no per-call cost).
Fields: `jit_hook_enabled` + `jit_ever_compiled` on the Process (dreamvm-process).
This is a dispatch-loop + per-process change: codegen-sensitive (the C12-C16 lesson)
and needs a QUIET host for a reliable A/B (this box is saturated -- absolute numbers
are noise, only the interp-vs-jit delta on the same box is meaningful, and a codegen
perturbation is easy to miss under that noise). That is the concrete next task for
net-neutrality, deliberately NOT rushed on a saturated box.

## Part 2 skip bitmap LANDED 2026-07-02 (Option A) -- ~2-3% recovered

Option A shipped (`perf(jit)` commit). Per-module `OnceLock<Arc<[AtomicBool]>>`
on `DreamModule`, `jit_skip_get(ip)` = one relaxed atomic load, `jit_skip_mark(ip)`
lazily allocates one bit per instruction and sets it on `InterpreterOnly`.
Replaces the thread-local `RefCell<HashSet<(module_ptr, ip), FxHash>>` probed on
every `op_call`/`op_call_only`/`op_call_ext`. The field is plain data on the IR
(no JIT-crate dep); the monotone skip decision makes `Relaxed` sufficient.

**Measured (quiet box, `ping_pong_bench`, 13-round interleaved min+median,
JIT-old-thread-local vs JIT-new-bitmap):** old min 1557ms / median 1600ms; new
min 1528ms / median 1549ms -- **~2% min, ~3% median**, narrowing the gap to the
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
vs the no-cold merged binary, interp floor as noise reference). Result: **a wash**
-- min deltas +33 / -3 / +1 ms, median deltas +19 / -17 / +9 ms across the three
batches (batches disagree in direction; magnitudes ride the ~1550ms noise floor).
No reliable win, so REVERTED (measure-first: don't carry an unproven codegen hint;
LLVM likely already outlines a once-called helper of this size). The residual
message-passing gap after the skip-bitmap is now ~1-1.5% vs interp -- close to
net-neutral, and small enough that the remaining lever is the coarse-grained
const-generic `run<const JIT: bool>` split (a whole hook-free monomorphization),
not per-call codegen nudges.

The runtime `jit_maybe_useful` bool that would remove the hook ENTIRELY for
JIT-useless processes was DISPROVED (see the "Runtime cold-hook gate" section --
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
  costs memory in non-JIT builds -- so use a `OnceLock<Box<[AtomicBool]>>` lazily
  allocated on first skip (empty/untouched in non-JIT builds, since the alloc site
  is `cfg(unsafe-jit)`), OR keep it out of the IR via option B.
- **Option B (layering-clean): cache the current module's skip bitmap pointer on
  the Dispatcher.** Keep a thread-local `HashMap<module_ptr, Box<[AtomicBool]>>`
  but have the Dispatcher cache `cur_module_skip: Option<*const [AtomicBool]>`,
  refreshed only when `cur_module` changes (rare -- cross-module calls). Then the
  per-call check is a cached-pointer + array index -- no thread-local, no hash.
  This keeps the JIT state out of dreamvm-ir.

Either turns the per-call check from (thread-local + RefCell + FxHash) into a
single array load. Expected: the JIT goes win-or-neutral on message-passing while
keeping the compute win -> it can default on.

## Validation (codegen-sensitive -- the C12-C16 lesson)

The dispatch loop is codegen-fragile: measure on a QUIET host with long runs (the
`instruction-shrink` A/B lesson), both the compute win (parscale) AND the
message-passing regression (pingpong, gs_pingpong) must be checked, plus the
interpreter build must be UNCHANGED (the `cfg(unsafe-jit)` code compiles out).
Then the full `unsafe-jit` differential + workspace.

## Current snapshot 2026-07-02 (post skip-bitmap, JIT vs interp, fresh main binaries)

`dream run` fixture A/B, 9-round interleaved min+median, quiet box:

| workload            | interp min/med | jit min/med | read                          |
|---------------------|----------------|-------------|-------------------------------|
| `fib:fib/1 35`      | 2557 / 2680    | 2581 / 2646 | **NEUTRAL** -- fib is self-recursive, JIT compiles only LEAVES, so fib runs in the interpreter (recursion cliff) |
| `ping_pong_bench 150k` | 1492 / 1530 | 1524 / 1564 | **~2% slower** -- residual message-passing gap (down from 5-7% pre-skip-bitmap) |

The compute WIN (1.64x, robust) is on `parscale` -- a LEAF-heavy compute workload
(`busy/1` tight-loop leaves the JIT compiles). fib gets nothing because its hot
function IS the recursion. **Strategic takeaway:** with leaf-only compilation the
JIT wins only on leaf-heavy compute and is neutral on RECURSIVE compute -- which is
most real Erlang. So the recursion deopt cliff (`jit-recursion-deopt.md`) is not a
"nice to have": it is what turns the JIT from "wins on a narrow leaf-heavy slice"
into "wins on compute generally." The skip-bitmap got message-passing to
near-neutral; the recursion cliff is the compute unlock.

## Bigger picture

Two things must both hold before `unsafe-jit` defaults on: (1) this net-win fix
(win-or-neutral everywhere -- skip-bitmap landed, ~2% residual on pure
message-passing, const-generic split is the only lever left to zero it), and (2)
the JIT's correctness cliff closed for the safe subset it compiles (the recursion
deopt side-table, `jit-recursion-deopt.md`, so a compiled leaf never mis-behaves)
-- which is ALSO the lever that extends the compute win to recursive code (see the
snapshot above). This doc is (1)'s scope; the A/B rig is the three escripts in
`docs/perf/rigs/` plus the `dream run` fixture A/B above.
