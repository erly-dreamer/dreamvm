# Production-default cold-start spot -- 2026-07-22

The ordinary selector-free production build uses the measured 202-entry
Stored archive policy and leaves the BootImage detached. On this quiet-host
spot, integrated embedded OTP boot-to-ready measured 113.49 ms and a fresh
production CLI process measured a 415.434 ms median. All 74 boot modules used
the embedded archive and all 74 image admissions were `NotConsidered`.

This confirms the final shipping configuration after the archive-policy and
BootImage decisions. It does not repeat the completed image A/B, run an
all-Deflated subject, or measure the historical synthetic
`kernel_boot_to_ready` row. The separate `<100 ms` goal therefore remains open.

## Method

The subject was a clean ordinary release build at
`aa887cdc445b16f66c8328dc438d6ad66637f2b1`, using the pinned OTP 29.0.1,
rustc 1.94.0, and Cargo 1.94.0. The host was Linux 7.1.3 on an Intel Core Ultra
9 285HX. The run was pinned to CPUs 0-7; all eight reported the `powersave`
governor. No governor or cache state was changed.

After building and checking a detached-image diagnostic, the campaign settled
for 45 seconds. Two retained process/load snapshots showed no relevant Cargo,
rustc, BEAM, benchmark, or perf processes and ended at 99% idle with 0% I/O
wait. A watcher repeated that process scan every 250 ms during measurement: all
134 scans were clear. The canonical invocation was:

```console
taskset -c 0-7 env \
  -u DREAM_EMBED_OTP_ROOT \
  -u DREAM_EMBED_OTP_ARCHIVE \
  -u DREAM_EMBED_OTP_BOOT_IMAGE \
  -u DREAM_EMBED_OTP_ZIP_POLICY \
  -u DREAMVM_INTERNAL_ENABLE_OTP_BOOT_IMAGE \
  PRODUCTION_DEFAULT_SPOT=1 REPS=10 FULL_EVIDENCE=1 REQUIRE_CLEAN=1 \
  REPORT_OUT=<report> scripts/perf-cold-start.sh
```

The ten process observations used a warm host page cache. This is fresh
process/VM startup, not first access after dropping OS caches. Criterion's
range below is its 95% confidence interval. The process spread is the median
absolute deviation (MAD).

## Results

| Boundary | Result | Supporting range or spread |
| --- | ---: | ---: |
| Integrated embedded OTP boot-to-ready, image detached | 113.49 ms | 112.82-114.20 ms |
| Production CLI `erl -noshell -eval halt(0).` | 415.434 ms median | 1.476 ms MAD |
| Resource-observer process wall | 418.476 ms median | 10 repetitions |

The ten primary process observations ranged from 411.557 to 427.754 ms.
Repeated `perf stat` observations recorded 1.116 billion instructions, 0.501
billion cycles, and 126.04 ms task clock. Their reported relative standard
deviations were 0.01%, 0.17%, and 0.26%, respectively, with every event running
100% of the time. The resource lane recorded 125,652 KiB peak RSS, 14,224
median minor faults, and zero median major faults.

These values closely reproduce the earlier Stored-policy, image-disabled
closeout rows: 113.35 ms integrated and 416.375 ms process wall. The spot is a
configuration confirmation rather than a new cross-policy performance claim.

## Attribution

The diagnostic resolved, prepared, and published 74 unique modules. All came
from the embedded archive; 70 reads were Stored and four were Deflated. It
reported 31,157 us parsing, 22,522 us lowering, 59,587 us preparing, 5,242 us
resolving, 1,296 us reading the archive, and 13 us publishing generations.
Resolution contains archive-read time, so those observations are not additive.

Admission was exactly the production-detached shape: zero image entries
accepted, zero raw fallbacks, and 74 entries not considered. The resolved,
prepared, and published module populations share one digest, confirming the
same 74-module population crossed each stage.

## Production identity

The selector was absent and every embedded archive override was scrubbed. The
archive classified as `boot-beams-stored`: 202 Stored entries and 1,326
Deflated entries, 43,946,674 bytes total, SHA-256
`57effe9cf90b77d98d2f84b0ec88d4f917120d93a35df9387ae8b649ec9ca673`.
The carried 202-module BootImage remained detached.

The ordinary production release was 135,156,384 bytes with SHA-256
`db4197b0fb5376bff50fbe4fc0740006e46e2a6f827c8797cd13d7a79fbe15aa`.
Before Criterion built its OTP-only benchmark subject, the harness copied that
exact executable to on-disk scratch. Every production wall, counter, resource,
diagnostic, and post-measurement identity check used the immutable copy. Cargo
later replaced the mutable release-path executable with its feature-specific
benchmark build, but the measured copy retained the original size and digest.
This is the expected overwrite that the snapshot boundary prevents from
changing the process subject.

## Raw evidence

The [canonical schema-v1 report](production-default-cold-start-spot-2026-07-22.json)
retains all ten ordered process observations, the Criterion interval, counter
repeat variability, resources, exact archive and executable identities,
admission and stage diagnostics, scrubbed environment, toolchain, host, CPU,
and affinity provenance. Its SHA-256 is
`bee31a7c41644fe20db919954f2fa731a0dc8db3eaff29f616731f857d80921c`.
