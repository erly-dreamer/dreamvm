# dreamvm-interp rejected performance changes

## Complete borrowed native loop regions

- **Idea:** execute complete source-derived counter loops in generated native
  code with borrowed frames
  ([ADR 0056](../../decisions/0056-complete-borrowed-native-loops.md)).
- **Verdict:** `reopen`. Rejected only because +S1 missed a fixed 20 percent
  requirement that no longer applies.
- **Evidence:** 2026-10-12, three paired runs on the maintained counter row:
  whole-command task-clock -14.84% at +S1, -23.28% at +S4. The append and
  regression-control rows were not run. See the
  [screen record](../runs/c1-c3-broader-runtime-2026-10-11.md#complete-borrowed-loop-candidate-screen-2026-10-12).
- **Source:** deleted with the feature; ADR 0056 specifies it.
- **Reopen when:** now. Weigh the measured gain against the native loop
  product's code and audit cost, and run the append and regression rows.

## Exact 32-bit big-endian bit-match command

- **Idea:** recognize the `EnsureAtLeast(32, 8)` + unsigned big-endian 32-bit
  `Integer` command pair in the shared bit-match command engine and read one
  `u32` directly, for the interpreter, AOT, and JIT alike.
- **Verdict:** `reopen`. Rejected because instructions barely moved, although
  JIT cycles improved by 12.79%; cycles alone were judged insufficient.
- **Evidence:** 2026-08-02, nine alternating rounds on the
  `jit_bitmatch:sum32/2` fixture: interpreter instructions -0.05%, JIT
  instructions -0.15%, JIT cycles -12.79%. See the
  [rejection record](../runs/bitmatch-shared-command-rejection-2026-08-02.md).
- **Source:** described in that record (a guarded fast path ahead of the
  generic command engine; no native ABI change).
- **Reopen when:** now. A cycle win is a win; judge it against the size of
  the special case.
