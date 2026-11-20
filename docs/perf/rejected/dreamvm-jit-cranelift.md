# dreamvm-jit-cranelift rejected performance changes

## Prepared BIF effects in source-derived native loops

- **Idea:** Replace repeated host setup around `counters:add/3` with a
  source-derived native counter loop and an invocation-scoped BIF effect.
- **Verdict:** Slower. Delete the direct default-off feature and the complete
  product, provider, artifact, and invocation boundary. Product discriminant 8
  and role codes 21 through 23 now decode as unknown. The ordinary fixed-counter
  projection and its shared BIF primitive remain.
- **Evidence:** On 2026-10-24, the real `subsys_counters:run(4, 3000000)` CLI
  workload returned `{4,3000000,12000000}` in every observation. Seven A/A
  and seven interleaved A/B repetitions measured median child CPU increasing
  from 1.076426 s to 10.882076 s (+910.95%). User instructions increased
  750.59% (about 8.506x). A/A CPU drift was -0.827%. The candidate enabled
  only the JIT crate's direct `prepared-effect-loop-jit` feature over the
  ordinary release baseline. Toolchain and paired measurement controls are in
  the [2026-10-24 runtime cost campaign](../runs/runtime-cost-refresh-2026-10-24.md).
  This is one direct CLI counter row; S4 and append were not measured, and no
  original-basket recovery claim follows from it.
- **Replay:** Rebuild the ordinary release binary and the candidate with only
  the JIT crate's direct `prepared-effect-loop-jit` feature from their source
  states. Use the same fixture, expected stdout, and selected core:

  ```console
  python3 scripts/perf-fixed-compare.py --baseline <ordinary-binary> \
    --candidate <candidate-binary> --cpu <selected-core> --reps 7 \
    --task-cpu wait4-total --output <outside-repo-result.json> \
    --expected-stdout <expected-output> -- run subsys_counters.beam \
    subsys_counters:run/2 4 3000000 --pa <fixture-dir>
  ```
- **Source:** [ADR 0057](../../decisions/0057-prepared-bif-effects-in-native-loops.md)
  records the rejected design and its limits. The candidate implementation
  was deleted; use source history only if reconstructing the measured peer.
- **Reopen when:** A materially different mechanism has its own decision,
  semantic qualification, and matched complete-consumer comparison against the
  then-current ordinary product.

## Short scalar leaves through the current ready-callee boundary

- **Idea:** Enable short scalar-leaf nomination and readiness while disabling
  host `ArithmeticScalarCalls` arithmetic projection for supported short
  integer leaves. The direct-crate default-off `native-leaf-policy` feature
  sends actual callees through the existing execution-word exit ABI 2.0.
- **Verdict:** Reject as slower. Restore ordinary nomination and projection;
  remove the experiment feature and candidate-specific scaffolding. The
  baseline already executes a cheap host scalar projection. This experiment
  does not provide a machine-native link or close S4.
- **Evidence:** On 2026-10-21, matched ordinary jemalloc CLI release peers run
  the unchanged real `jit_callext_a:run(5000000, 0)` fixture, checking result
  `12500002500000`. the selected CPU, seven A/A and seven interleaved A/B repetitions
  include startup and teardown. Median wait4 child CPU rises from 226.766 ms
  to 12231.473 ms (+5293.874%); user instructions rise from 4213696807 to
  143674751543 (+3309.708%), and cycles rise 5596.866%. Target A/A CPU changes
  -0.374%. The nested-native control has -3.417% CPU with overlapping ranges
  and -0.019% instructions, which establishes no gain. Fibonacci 37 changes
  +0.102% CPU and +0.004% instructions, within noise. All RSS ranges overlap.
  Actual cold and warm callee entry, return, overflow deopt and boxed-input
  refusal are independently qualified on real fixtures. Four additional A/A
  and four A/B target repetitions confirm the result: 226.3785 ms baseline
  versus 12275.768 ms candidate (+5322.674% CPU), +3309.701% instructions and
  +5671.370% cycles. Initial and confirmation phases are preserved separately,
  giving eleven paired A/B target observations.
- **Reopen when:** A concrete cheaper call boundary can compete with existing
  host scalar projection on complete consumers without changing admission,
  epoch, refusal, root or reduction contracts. Merely nominating short leaves
  through the current handoff is not such a boundary.

## Broader compiler type-fact guard elision

- **Idea:** Use trusted Type-chunk facts to remove arithmetic tag guards and
  overflow checks beyond the narrow `IsInteger` consumer.
- **Verdict:** The July 2026 same-binary experiment measured no useful gain.
  erlc had already removed many true tests, and DREAM's unboxed lattice
  bypassed the same hot integer guards. Recursion CLIF was identical with
  facts enabled and disabled. This is a result for the old engine and these
  workloads, not a current performance guarantee.
- **Evidence:** Interleaved release `instructions:u` with facts enabled or
  disabled by `DREAM_JIT_NO_TYPE_FACTS`. All changes were inside the reported
  approximately 0.02% instruction-count variation; cycles, latency and current
  complete-consumer recovery were not established by this comparison.

| Workload | Facts disabled | Facts enabled | Change |
| --- | ---: | ---: | ---: |
| `fib(37)` | 2,900,408,869 | 2,900,397,467 | -0.0004% |
| `rec_mutual:mf(40)` | 12,421,792,133 | 12,421,637,690 | -0.0012% |
| `subsys_binparse(64k, 200)` | 2,870,028,114 | 2,869,941,142 | -0.0030% |
| `jit_tailchain(20m)` | 454,624,117 | 454,647,503 | +0.0051% |

The [core-code scope](../../crates/dreamvm-core-code.md) owns bytecode metadata and
module validation. The compiler still has a narrow integer-fact consumer;
this rejection does not remove it or permit facts to replace memory-safety
checks. Reopen a broader consumer only on a current guard-dense workload whose
remaining generated guard disappears and whose complete CPU/latency cost
improves without changing exact reductions, yield behavior, or OTP results.

## Pooling old-engine recursion continuation buffers

The July 9, 2026 experiment replaced small continuation Vec allocations with a
bounded thread-local free list. Five-run hardware counters reported +0.06%
instructions for mutual recursion and +0.09% for Fibonacci at the ordinary
burst, and +0.28% in a yield-heavy mutual-recursion control. The host was
contended; timing did not qualify a win. Profiling reduced malloc activity but
added pool bookkeeping, while the yield-state Drop cost remained. The old
state also retained shared compiled-site metadata, so removing Vec allocation
did not remove its reference-count traffic.

Reject that pool design. Its old continuation types and engine are retired;
do not reconstruct them to repeat the experiment. For a new runtime consumer,
attribute allocation, shared-owner traffic, and resume work separately before
introducing a cache. Fewer allocation calls alone do not establish lower CPU,
latency, or retained memory.
