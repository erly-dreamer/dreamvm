# JIT net-win -- the blocker to defaulting `unsafe-jit` ON

- **Goal**: `unsafe-jit` is intended to become the DEFAULT once proven a real net
  win across workloads (the feature flag then exists only so safety-conscious
  users can opt OUT). This doc is the measured net-win status + the ONE blocker.
- **Status**: MEASURED 2026-07-02. The JIT is a net win on COMPUTE but a net LOSS
  on MESSAGE-PASSING -- so it cannot default on yet. Blocker identified + fix
  designed.

## The A/B (this box, +S1, interpreter build vs `--features unsafe-jit`)

| workload | interp | unsafe-jit | JIT verdict |
|---|---|---|---|
| parscale +S1 tree (compute: self-tail loops + fixnum arith) | 4548 ms | **2906 ms** | **1.56x FASTER** |
| pingpong 400K (bare send/receive) | 1698 ms | 1837 ms | **8% SLOWER** |
| gen_server:call 300K (the real app class) | 3509 ms | 4105 ms | **17% SLOWER** |

The JIT delivers on compute (self-tail loops + the landed fixnum-arith
specialization compile). It REGRESSES message-passing -- which is the
app-latency exit-criterion class -- so defaulting it on today would REGRESS the
gate. The earlier "net-loss fix" (`jit-admission-policy.md`) only covered fib/
sieve (compute); message-passing was never A/B'd.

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

## (superseded) The earlier part-2 idea: a per-module skip bitmap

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

## Bigger picture

Two things must both hold before `unsafe-jit` defaults on: (1) this net-win fix
(win-or-neutral everywhere -- the concrete next task), and (2) the JIT's
correctness cliff closed for the safe subset it compiles (the recursion deopt
side-table, `jit-recursion-deopt.md`, so a compiled leaf never mis-behaves). This
doc is (1)'s scope; the A/B rig is the three escripts in `docs/perf/rigs/`.
