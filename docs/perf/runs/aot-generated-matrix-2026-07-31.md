# Generated AOT workload matrix: 2026-07-31

This A4 run repeats the generated-release matrix on an otherwise idle host.
It closes the measurement inventory for the current private AOT boundary:
build time, retained object and executable size, readiness, faults, RSS, and
representative instruction counts all have current-tree evidence. It does not
close semantic certification or make AOT a supported user workflow.

## Subjects

The production generator assembled one explicit OTP-profile application with
the committed `rec_mutual.beam` and `float_arith.beam` fixtures. The matched
fallback executable came from the same ejected project with only the static
catalog and link plan replaced by valid empty forms. Dependencies, features,
release profile, generated main, application archive, runtime archives, and
ordinary dynamic JIT policy stayed matched.

Generated AOT, generated fallback, and pinned OTP returned the expected result
for both workloads:

- retained static: `rec_mutual:mf(40)` returned `102334155`;
- typed bytecode: `float_arith:fadd_repeat(5000000)` returned `true`.

Generated static-catalog certification observes native attempts and
completions for retained recursion across scheduler slots. The float-register
loop is recorded as rejected, makes no static native attempt or completion,
and is outside dynamic native admission.

## Instructions

Counts are user instructions from seven `perf stat` repetitions with each
workload's zero-work invocation subtracted. Every event ran 100 percent of the
time.

| Workload | Generated AOT net | Generated fallback net | AOT/fallback |
| --- | ---: | ---: | ---: |
| Retained mutual recursion | 14,588,081,664 | 15,726,787,810 | 0.927594 |
| Typed float fallback | 19,349,108,224 | 19,347,760,083 | 1.000070 |

Retained and fallback workload relative standard deviations were 0.00 percent
and 0.08 percent for mutual recursion, and 0.00 percent for both float rows.
The retained result reproduces the earlier resume-fixed attribution. The
neutral typed-fallback control supports attribution to retained text rather
than an unmatched executable or runtime policy.

Pinned OTP net instructions were 12,005,715,596 for mutual recursion and
490,195,969 for the float loop. The retained generated row used 1.215095 times
OTP's instructions for this workload. These ratios measure physical work, not
elapsed speed.

## Artifacts

| Artifact | Generated AOT | Fallback | AOT delta |
| --- | ---: | ---: | ---: |
| Executable | 118,882,152 B | 118,841,992 B | 40,160 B |
| Native objects | 31,136 B | 0 B | 31,136 B |
| Native manifests | 3,410 B | 0 B | 3,410 B |

The generated application archive is 3,345 bytes. These are exact properties
of the measured generated inputs and executables.

## Quiet-host boundaries

Before the harness started, the 32-logical-CPU host had a one-minute load of
0.92 and no Cargo, Rust, BEAM, Mix, or rebar process. The harness was the only
build and VM workload during the campaign. The governor remained `powersave`.

The cold generated build took 75.859 seconds and the locked warm build took
0.554 seconds. Each is one sample. The matched-control setup took 0.824
seconds, but it is not a product build-time row.

| Readiness boundary | Generated AOT | Fallback |
| --- | ---: | ---: |
| Ready median (MAD) | 43.367 ms (0.527) | 43.493 ms (2.187) |
| Ready range | 39.858-46.945 ms | 39.233-53.225 ms |
| RSS median (MAD) | 268,772 KiB (3,856) | 265,140 KiB (2,676) |
| Minor-fault median (MAD) | 3,483 (149) | 3,303 (58) |
| Major-fault median | 0 | 0 |

Alternating order and ten samples show no meaningful readiness advantage at
this boundary. The observed 3,632 KiB median RSS difference is smaller than
the AOT row's median absolute deviation, so it is not evidence of a stable RSS
penalty or benefit. Fault rows likewise remain observations rather than a
product claim.

The measurement inventory is complete enough for the eventual product
decision. That decision remains blocked on the open semantic matrix, not on a
missing wall or procfs row.

The [canonical schema-v3 report](aot-generated-matrix-2026-07-31.json) contains
source provenance, toolchain and host inventory, ordered samples, exact fixture
and executable digests, and all counter baselines. Its SHA-256 is
`886dfa51db13fc15c5ef07879cf8bc23c260c4dea6eea60e4f6e5eed9b55e512`.
