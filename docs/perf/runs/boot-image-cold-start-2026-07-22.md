# OTP boot archive and BootImage closeout -- 2026-07-22

The bounded hybrid archive is a real startup improvement. Storing the 202 BEAM
entries selected by OTP's own no-dot boot script reduced the primary embedded
CLI median by 3.25% and the integrated boot-to-ready estimate by 8.00%, while
adding 2,028,592 bytes to the embedded archive. It improved every measured
Erlang, Elixir, and Gleam workload in both image modes by 1.96% to 4.70%.
Those policy comparisons use separate policy-specific executables. This is
enough evidence to promote the hybrid policy in a separate implementation
change.

The current pre-lowered BootImage activation is not an accelerator on this
path. Against the same executable and archive, enabling it made the primary
embedded CLI row 3.50% to 3.58% slower, retired 17.13% to 18.78% more
instructions, and raised peak RSS by 10.89% to 11.46%. It did skip most raw
parse and lowering work, but image attachment and admission did not repay their
total cost. Do not extend the image set or make a startup-performance claim
from this implementation. A follow-up must remove that default activation cost
or retire the carrying path before calling the boot-performance arc complete.

The separate historical synthetic kernel row measured 106.04 ms and 105.69 ms
and therefore still misses its `<100 ms` bar. It is narrower than the public
integrated and process boundaries below and is not the archive-policy decision
boundary.

## Method

Both campaigns used commit `785fc7bd9ac4deb7bcb8990fcde2afb8c2acfa6e`,
the pinned OTP 29.0.1 and Gleam 1.15.0, rustc 1.94.0, and the slot-4 disk-backed
Cargo target. The host was Linux 7.1.3 on an Intel Core Ultra 9 285HX. Runs were
pinned to the homogeneous performance-core set 0-7; all eight reported the
`powersave` governor. No governor or cache state was changed.

Each exact policy subject and benchmark was prebuilt, followed by a 45-second
settle and two process/load snapshots. The canonical invocation was:

```console
taskset -c 0-7 env OTP_ZIP_POLICY=<policy> \
  REPS=10 FULL_EVIDENCE=1 REQUIRE_CLEAN=1 \
  REPORT_OUT=<report> scripts/perf-cold-start.sh
```

The harness used AB/BA alternating enabled/disabled order, ten observations per
side, one binary per policy, and a warm host page cache. This measures fresh
process/VM startup, not first access after dropping OS caches. The report's
Criterion estimates are 95% confidence intervals. Wall rows use medians and
median absolute deviations (MAD).

The first deflated attempt was discarded because a Waymancer build overlapped
its tail. It is not one of the reports below. A later identity-oracle BEAM probe
was caught during the stored-policy settle, before sampling; the campaign
waited for that process to exit and completed a new 45-second settle and two
clean snapshots. Periodic and post-run scans found no external Cargo, rustc,
nextest, BEAM, or benchmark processes during either retained campaign. Final
vmstat snapshots were 99% idle with 0% I/O wait.

## Criterion rows

Times are milliseconds. Parentheses contain the lower and upper bounds.

| Row | Deflated | 202 boot BEAMs Stored | Stored change |
| --- | ---: | ---: | ---: |
| `scheduler_init` | 0.512 (0.510-0.513) | 0.511 (0.510-0.513) | -0.13% |
| historical `kernel_boot_to_ready` | 106.04 (105.46-106.46) | 105.69 (105.16-106.40) | -0.33% |
| disk OTP boot-to-ready | 120.18 (119.07-120.81) | 120.03 (118.82-120.71) | -0.12% |
| embedded bundle construction | 1.130 (1.130-1.131) | 1.126 (1.125-1.128) | -0.39% |
| embedded boot, image enabled | 136.83 (136.33-137.26) | 125.89 (124.98-126.52) | **-8.00%** |
| embedded boot, image disabled | 123.70 (122.63-124.32) | 113.35 (112.66-113.80) | **-8.37%** |

Within a policy, image activation made the integrated row 10.61% slower for
Deflated and 11.06% slower for Stored boot BEAMs. The non-overlapping intervals
make both the archive-policy win and the image-activation loss unambiguous on
this host.

## Process and language rows

Times are median milliseconds with MAD in parentheses. Within each policy, an
enabled/disabled pair uses the same executable with only image attachment
changed. The Stored-change column compares separate policy-specific
executables.

| Row | Deflated | Stored | Stored change |
| --- | ---: | ---: | ---: |
| embedded CLI, image enabled | 445.762 (1.590) | 431.266 (0.783) | **-3.25%** |
| embedded CLI, image disabled | 430.709 (1.106) | 416.375 (2.431) | **-3.33%** |
| Erlang escript, image enabled | 579.306 (3.268) | 563.618 (2.776) | -2.71% |
| Erlang escript, image disabled | 565.460 (2.650) | 548.732 (1.835) | -2.96% |
| Elixir eval, image enabled | 710.874 (2.029) | 696.906 (2.885) | -1.96% |
| Elixir eval, image disabled | 715.044 (0.666) | 701.047 (1.494) | -1.96% |
| warmed Gleam run, image enabled | 298.690 (2.595) | 285.104 (2.394) | -4.55% |
| warmed Gleam run, image disabled | 282.944 (3.537) | 269.635 (1.174) | -4.70% |
| disk DREAM CLI | 436.246 (2.149) | 435.023 (1.342) | -0.28% |
| pinned C BEAM | 113.457 (4.589) | 114.512 (0.785) | +0.93% |

The disk and C-BEAM controls do not consume the embedded archive, and their
small cross-campaign movement bounds ordinary run drift. The image effect is
also consistent across archive policies:

| Same-binary pair | Deflated image effect | Stored image effect |
| --- | ---: | ---: |
| embedded CLI | +3.50% slower | +3.58% slower |
| Erlang escript | +2.45% slower | +2.71% slower |
| Elixir eval | 0.58% faster | 0.59% faster |
| warmed Gleam run | +5.57% slower | +5.74% slower |

The small Elixir improvement does not reverse the central OTP, Erlang, Gleam,
counter, or memory result.

## Counters and resources

Counters are repeated-run means from `perf stat -r 10`, with perf-reported RSD.
Every event ran 100% of the time. Instruction RSD was at most 0.01%, cycle RSD
at most 0.22%, and task-clock RSD at most 0.36%. Resource wall time, peak RSS,
and fault fields are medians over ten repetitions. Resource collection is an
independent corroborating lane, not the primary AB/BA row.

| Policy / image | Instructions | Cycles | Task clock | Resource wall | Peak RSS | Minor / major faults |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Deflated / enabled | 1.451 B | 0.644 B | 152.64 ms | 447.102 ms | 128,476 KiB | 13,976 / 0 |
| Deflated / disabled | 1.239 B | 0.573 B | 138.90 ms | 431.124 ms | 115,864 KiB | 13,284 / 0 |
| Stored / enabled | 1.375 B | 0.595 B | 142.58 ms | 436.393 ms | 130,292 KiB | 13,522.5 / 0 |
| Stored / disabled | 1.158 B | 0.521 B | 129.22 ms | 421.935 ms | 116,900 KiB | 13,814.5 / 0 |

Compared with disabled mode, image activation added 17.13% instructions,
12.33% cycles, 9.89% task clock, and 10.89% peak RSS under Deflated. Under
Stored it added 18.78% instructions, 14.23% cycles, 10.34% task clock, and
11.46% peak RSS. Both modes had zero major faults.

## Attribution

Times are aggregate microseconds from the conditional load trace. Resolution
contains archive-read time, so those columns must not be added.

| Policy / image | Archive read | Raw parse | Raw lower | Prepare | Resolve | Publish | Admission |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Deflated / enabled | 12,749 | 2,042 | 1,228 | 59,371 | 17,231 | 20 | 70 accepted, 4 raw fallback |
| Deflated / disabled | 11,600 | 32,878 | 23,562 | 64,288 | 16,042 | 20 | 74 not considered |
| Stored / enabled | 1,658 | 2,150 | 1,249 | 59,139 | 6,180 | 23 | 70 accepted, 4 raw fallback |
| Stored / disabled | 1,230 | 32,914 | 23,441 | 64,053 | 5,945 | 25 | 74 not considered |

Storing the selected entries removes about 11 ms of archive read/decompression
and resolution time. The image removes most raw parse/lower work, but accepted
preparation still costs about 59 ms and the executable also pays image
attachment/admission outside these per-module trace totals. The four typed raw
fallbacks are the expected `erts` modules absent from the generated image:
`init`, `prim_net`, `prim_socket`, and `socket_registry`.

## Size and identity

| Subject | Deflated | Stored | Change |
| --- | ---: | ---: | ---: |
| Embedded OTP archive | 41,918,082 bytes | 43,946,674 bytes | +2,028,592 (+4.84%) |
| DREAM executable | 105,037,680 bytes | 107,069,296 bytes | +2,031,616 (+1.93%) |
| BootImage | 11,951,271 bytes / 202 modules | 11,951,271 bytes / 202 modules | none |
| ZIP methods | 0 Stored / 1,528 Deflated | 202 Stored / 1,326 Deflated | bounded boot set |

Exact identities:

- Deflated archive: `5108fe3df53b1f4553fba4f6516e4611c2c1cc07f705fd05032bb2c8768eb1f6`.
- Stored archive: `57effe9cf90b77d98d2f84b0ec88d4f917120d93a35df9387ae8b649ec9ca673`.
- Deflated executable: `eb3a1db2a1be298206b121d3cc495344af0525408a70b9004801a7c7aa69de8e`.
- Stored executable: `a28b0d63432c3136db18cf705a58733e026e54ded127c5c7257b3ccd46fa1b01`.
- Deflated-paired BootImage: `fdfff7e7aac6cfc18dbf85b640392c1827a8d0d83889365b929b09c1227fce4b`.
- Stored-paired BootImage: `9749ced14c9e312adb7e44ed7e3abb589f870902ab49328c1924a2dc496e6f19`.

## Raw evidence

The canonical schema-v4 reports retain every ordered observation, confidence
interval, counter repeat/RSD, resource value, diagnostic digest, command
description, archive method/byte total, toolchain version, host identity, and
CPU provenance:

- [Deflated report](boot-image-cold-start-2026-07-22-deflated.json), SHA-256
  `5af0828ed24436faea18ed32d2c95951237d90606a9699f257c28aa9334aa7c4`.
- [Stored boot-BEAM report](boot-image-cold-start-2026-07-22-boot-beams-stored.json),
  SHA-256
  `7a22c29ca1731f12956aa09d49b96e7cefdcdae33a637ed7b5fa2141915a9527`.

## Decision

Treat the exact, script-derived 202-entry Stored policy as the measured
implementation target; the current default remains all-Deflated until a
separate adoption change lands. Do not widen the set without another
size/latency comparison. Do not present the current BootImage as a startup
accelerator or extend it to Elixir/application images. Its exact-source
fallback and relocatable artifact work remain valid substrate, but current
automatic activation does not earn its runtime cost. Keep the historical
`<100 ms` goal open and measure any default-changing implementation against
these same report rows.
