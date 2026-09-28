# Bit-match shared-command rejection: 2026-08-02

The exact aligned unsigned big-endian 32-bit command specialization does not
clear its instruction gate. The production-equivalent candidate saves 0.05%
of interpreter instructions and 0.15% of live-JIT instructions in the focused
field walk. It is rejected, and the backend-specific lowering and SSA cursor
packages remain closed.

The experiment is still informative. JIT cycles improved by 12.79%, but the
instruction result shows that decoding the two-command vector is not a
material retired-work bottleneck. The cycle-only result is insufficient to
justify permanent special-case code or a larger compiler representation.

## Candidate and semantic proof

The safe-Rust candidate recognized only this shared command shape:

```text
EnsureAtLeast(size = 32, unit = 8)
Integer(unsigned, big-endian, size = 32, unit = 1, destination)
```

It required a byte-aligned cursor and otherwise entered the existing generic
command engine. The specialization borrowed the context once, checked the
remaining bits, read one `u32`, advanced the cursor, and committed the small
integer destination. It added no native helper and changed no native ABI, so
the interpreter, retained AOT, and live JIT inherited one implementation.

Focused coverage proved exact 0, 24, 31, and 32-bit boundaries; ensure and
integer near misses; reversed and extra commands; unaligned fallback; a
34-bit residue failure; shared-context success and mismatch isolation; the
retained static `sum32/2` definition; and the real bit-syntax equivalence
fixture. The candidate also passed the repository gate before measurement.

An observability-only hit counter proved that the exact candidate branch ran
once per successful field. That counter is not present in production builds.
Its measured call added 23 instructions and 6 branches per field, enough to
distort the candidate comparison. The final decision therefore uses a second
binary with only that new hit-counter call suppressed. All existing tier,
match-attempt, helper-entry, uniqueness, commit, and rollback counters remained
enabled and exact.

The proof binary had SHA-256
`c780c0a11ab8db2eda82dd440e73303d88c51b94aec431744f0542310882e627`.
The production-equivalent measurement binary had SHA-256
`ba4fc4b3e4116cd72e4bf61f502c0aaf97cf374f6b77cc386af01987c2de51bf`.
The baseline binary had SHA-256
`e440fcb1a5ace772e164ae35ae3e0962f8d735416151c906a459b2b45096271a`.

## Measurement

The quiet-host run used the maintained real `jit_bitmatch:sum32/2` fixture.
Nine rounds alternated baseline and candidate order. Within each arm, mode
order also alternated. Every measured invocation walked a 1 MiB binary 64
times, extracting 16,777,216 fields. A matched zero-iteration process removed
loader, compiler, warmup, and process startup work from each sample.

The command below records the original validation and subtraction method. The
legacy probe and harness were retired with owning-term generated execution;
their source remains in Git history for reproducing this historical result.

```console
BITMATCH_PROBE_BIN=<exact-binary> \
  BITMATCH_BYTES=1048576 BITMATCH_ITERS=64 REPEAT=9 \
  scripts/perf_bitmatch_walk.py
```

Every JIT process proved cache insertion and native completion. Every walk
reported `N + 1` match attempts, helper entries, and unique projections, with
`N` commits, one terminal rollback, and no shared fallback.

| Mode | Baseline instructions/field | Candidate instructions/field | Instruction improvement | Baseline cycles/field | Candidate cycles/field | Cycle improvement |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Interpreter | 2,197.019 | 2,196.019 | 0.05% | 493.950 | 487.740 | 1.26% |
| Live JIT | 659.253 | 658.253 | 0.15% | 159.336 | 138.961 | 12.79% |

The specialization added 6 branches per field in both modes. Task-clock time
improved by 1.28% in the interpreter and 11.54% in the JIT. Instructions were
effectively deterministic across rounds; the cycle and task-clock direction
was stable enough to report but cannot override the failed instruction gate.

## Decision

Arc 5 requires at least 10% isolated instruction improvement and at least 5%
stable cycle improvement before an end-to-end binary-parse run can retain a
BM-4 candidate. The candidate fails the instruction half in both execution
modes and the cycle half in the interpreter. Running the larger subsystem,
AOT, and profile campaigns would not change that necessary-gate failure.

- Do not retain the shared-command specialization.
- Do not open fixed-field native lowering from this result.
- Do not open the SSA match cursor from this result.
- Preserve the generic shared command engine as the semantic implementation.
- Use BM-7 to re-rank the next native subject from global measured gaps.

This result also changes how future exact-path counters should be designed.
Per-operation proof counters can materially perturb a small hot loop. Use
them to certify activation, then make the retain decision with a
production-equivalent binary in which the proof-only counter is absent.
