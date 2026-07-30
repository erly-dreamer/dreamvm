# Generated AOT workload matrix: 2026-07-30

This A4 run measured one retained static workload and one certified typed
bytecode fallback through the private generated-release boundary. It supports
stable instruction attribution and exact artifact-size evidence. Concurrent
workspace gates raised one-minute host load from 5.31 to 15.15 during the run,
so build, startup, faults, and RSS remain diagnostic rows rather than
comparative performance evidence.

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
completions for the retained recursive entry. The float-register loop is
recorded as rejected, makes no static native attempt or completion, and is
outside dynamic native admission.

## Instructions

Counts are user instructions from seven `perf stat` repetitions with each
workload's zero-work invocation subtracted. Every event ran 100 percent of the
time.

| Workload | Generated AOT net | Generated fallback net | AOT/fallback |
| --- | ---: | ---: | ---: |
| Retained mutual recursion | 14,588,142,006 | 15,699,642,508 | 0.929202 |
| Typed float fallback | 19,349,535,777 | 19,348,384,359 | 1.000060 |

Retained and fallback workload relative standard deviations were 0.00 percent
and 0.06 percent for mutual recursion, and 0.00 percent for both float rows.
The retained-resume fix therefore removes the earlier instruction regression.
The effectively neutral typed-fallback control supports attribution to retained
text rather than an unmatched executable or runtime policy.

Pinned OTP net instructions were 12,006,047,664 for mutual recursion and
509,005,498 for the float loop. These generated-to-OTP ratios measure physical
work only. They are not elapsed-speed claims.

## Artifacts

| Artifact | Generated AOT | Fallback | AOT delta |
| --- | ---: | ---: | ---: |
| Executable | 118,382,512 B | 118,342,352 B | 40,160 B |
| Native objects | 31,136 B | 0 B | 31,136 B |
| Native manifests | 3,410 B | 0 B | 3,410 B |

The generated application archive is 3,345 bytes. These are exact properties
of the measured generated inputs and executables.

## Loaded-host diagnostics

The cold generated build took 101.852 seconds and the locked warm build took
1.635 seconds. Each is one sample. The matched-control setup took 0.999
seconds, but it is not a product build-time row.

| Readiness boundary | Generated AOT | Fallback |
| --- | ---: | ---: |
| Ready median (MAD) | 48.484 ms (3.608) | 49.559 ms (3.452) |
| Ready range | 43.585-52.997 ms | 42.292-59.985 ms |
| RSS median (MAD) | 82,812 KiB (300) | 83,732 KiB (1,424) |
| Minor-fault median | 7,079 | 7,217 |
| Major-fault median | 0 | 0 |

The host had 32 available logical CPUs with `powersave` governors. Concurrent
gates materially changed load during the campaign, and the readiness samples
remain noisy. No AOT build-time, startup, fault, or RSS advantage is claimed.
A quiet-host rerun remains required before those rows can close the broader A4
measurement gate.

The [canonical schema-v3 report](aot-generated-matrix-2026-07-30.json) contains
the clean source provenance, toolchain and host inventory, ordered samples,
exact fixture and executable digests, and all counter baselines. Its SHA-256 is
`1d87ded138980a3a7433965ccea20961bf24e91b872d86c3c815172de7fbd36b`.
