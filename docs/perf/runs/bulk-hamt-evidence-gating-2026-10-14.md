# Bulk HAMT evidence gating: module activation control

Documentation effect: maintainer evidence. Removing test-only bulk HAMT
counters and fault ordinals produces no measurable whole-command speedup in
this control. It simplifies production preparation without removing semantic
comparisons, fallible reservations, or checked topology bounds.

## Comparison

The baseline is the documentation-cleanup tip. The candidate adds sealed
Fragment span traversal and bulk HAMT evidence gating. Span traversal currently
has fixture-only callers. Exact source, erly revision, executable hashes,
fixture hash, command, samples, and host snapshots are in the
[raw comparison](bulk-hamt-evidence-gating-2026-10-14.json).

Both executables use ordinary release CLI defaults, built with Rust 1.95.0.
The host is an AMD Ryzen AI Max+ 395 with the powersave governor. All workers
pause builds and tests during measurement. The existing fixed-work comparison
runner pins CPU 2 and runs interleaved A/A and A/B comparisons with warmups and
seven repetitions per phase.

```console
dreamvm erl +S 1:1 -noshell -pz crates/dreamvm-test-fixtures/fixtures \
  -eval 'io:format("work_digest=~p~n", [map_ops_test:gc_overlay(alpha, alpha)]), halt().'
```

Every invocation reports `work_digest={second,34}`. Fresh VM invocation
activates the module's large literal HAMT stores through the bulk builder.
Appending the fixture path avoids shadowing OTP modules during boot.

## Results and limits

| Metric | A/A delta | Baseline median | Candidate median | A/B delta |
| --- | ---: | ---: | ---: | ---: |
| Retired user instructions | -0.019% | 5,223,030,631 | 5,225,780,463 | +0.053% |
| User cycles | -0.088% | 2,262,717,922 | 2,274,117,017 | +0.504% |
| Perf task-clock, ms | -0.300% | 462.17 | 464.52 | +0.508% |
| Workload peak RSS, KiB | +1.000% | 198,984 | 199,384 | +0.201% |

Sample ranges overlap. This result does not establish a speedup or a meaningful
regression. Whole-command counters include boot and the RSS observer process;
the RSS value itself comes from wait4 on the workload. Perf task-clock:u
retains its scheduled-clock provider; independent wait4 child user-plus-system
CPU was not collected. Literal activation is
only part of the command, so this is not an isolated bulk-builder measurement.
Repeated map updates within one VM are not repeated module activation.

The change is retained for removing proof bookkeeping from production while
preserving its test consumers. Existing bulk semantic, bounded-work,
reservation-fault, and module-literal activation tests pass. This control does
not update historical recovery standing or qualify the mixed-language runtime.
