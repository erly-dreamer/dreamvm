# Ideal-codegen study: what the most optimized output looks like, per scenario

Working directory for the v0.7 perf program's structural pass. Each scenario
doc derives the THEORETICAL BEST instruction sequence DREAM could emit given
its semantic obligations (reduction accounting, yield capability, GC safety,
deopt to interpreter), places DREAM's actual generated code and OTP BeamAsm's
actual generated code next to it, and decomposes the gap instruction by
instruction. The goal is theoretical-best, not OTP parity: where OTP carries
avoidable cost, the ideal is allowed to beat OTP.

Method per scenario:

1. Dump DREAM's generated code (`DREAM_JIT_DUMP_DIR=<dir> dreamvm run ...`,
   then the `objdump` line printed in the `.meta` file).
2. Dump OTP's generated code for the same module (`erl +JDdump true`, writes
   `<module>.asm` to CWD on load; the pinned OTP 29.0.1 supports it).
3. Static budget: count executed instructions along each hot path (call,
   return, per-iteration) in both outputs.
4. Dynamic anchor: `perf stat -r 3+` cycles/instructions on the focused
   workload. OTP must be pinned `+S 1:1 +sbwt none` or its scheduler
   busy-wait pollutes every counter (32-scheduler default inflated OTP fib
   cycles 2.6x in the first attempt).
5. Write the ideal sequence by hand. Every instruction in the actual output
   that the ideal does not need gets a named reason (regalloc shuffle,
   redundant guard, split reduction charge, dispatch overhead, ...) and an
   estimated count per node/iteration.

Cross-VM counter caveats (learned 2026-07-09):

- Raw process-wide counters are NOT comparable across VMs without scheduler
  pinning; use the in-band compute protocol of `scripts/perf-throughput.sh`
  for PASS/FAIL claims and pinned focused counters for budget analysis.
- Boot noise: `erl -noshell -eval` carries ~0.25B instructions of boot;
  `dreamvm run` of a bare `.beam` carries far less. Subtract or ignore only
  when the workload dominates by 10x.
- Instruction count alone can lose cycles and wall time (see
  `../runs/process-row-negative-probes-2026-07-08.md`, select-fold probe).
  Every keep/reject decision takes counters AND interleaved wall together.

Scenario docs:

- [`recursion-rows.md`](recursion-rows.md): fib / rec_mutual / tailchain: the
  typed continuation-stack design vs OTP's native-stack call/ret, measured
  budgets, the fat list, and the ideal sequences.
- [`process-rows.md`](process-rows.md): ring / gen_server: the scheduler slot
  seam and the receive/send path vs OTP's c_p-centered model; the
  current-process slot design this program commits to.
- [`reduction-model.md`](reduction-model.md): reduction accounting under
  monomorphization: bulk pre-baked charges, weight fidelity, and what fully
  disabling preemption buys (measured upper bound), with the fairness contract.

Prior art that constrains this study (do not re-run): packed continuation
words REJECTED (`../runs/jit-packed-continuation-negative-2026-07-08.md`),
isolated process-row probes REJECTED
(`../runs/process-row-negative-probes-2026-07-08.md`), cold-exit outliner
KEPT (`../runs/jit-fused-cold-exit-outliner-2026-07-08.md`).
