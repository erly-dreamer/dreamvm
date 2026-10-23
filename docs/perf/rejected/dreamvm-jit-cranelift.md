# dreamvm-jit-cranelift rejected performance changes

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
  `12500002500000`. CPU 8, seven A/A and seven interleaved A/B repetitions
  include startup and teardown. Median wait4 child CPU rises from 226.766 ms
  to 12231.473 ms (+5293.874%); user instructions rise from 4213696807 to
  143674751543 (+3309.708%), and cycles rise 5596.866%. Target A/A CPU changes
  -0.374%. The nested-native control has -3.417% CPU with overlapping ranges
  and -0.019% instructions, which establishes no gain. Fibonacci 37 changes
  +0.102% CPU and +0.004% instructions, within noise. All RSS ranges overlap.
  Actual cold and warm callee entry, return, overflow deopt and boxed-input
  refusal are independently qualified on real fixtures. The
  [dated record](../runs/native-leaf-policy-2026-10-21.md) owns frozen product
  relevant settings, commands, and measured conclusions. Four additional A/A
  and four A/B target repetitions confirm the result: 226.3785 ms baseline
  versus 12275.768 ms candidate (+5322.674% CPU), +3309.701% instructions and
  +5671.370% cycles. Initial and confirmation phases are preserved separately,
  giving eleven paired A/B target observations.
- **Reopen when:** A concrete cheaper call boundary can compete with existing
  host scalar projection on complete consumers without changing admission,
  epoch, refusal, root or reduction contracts. Merely nominating short leaves
  through the current handoff is not such a boundary.
