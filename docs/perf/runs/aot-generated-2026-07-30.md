# Generated AOT baseline: 2026-07-30

The integrated generated-executable harness completed its first clean A4
campaign. It assembled a real OTP-profile application through `dreamvm build`,
retained one exact AOT object in the release executable, matched pinned OTP's
`rec_mutual:mf(40)` result, and collected all artifact, readiness, resource, and
instruction rows.

The stable execution result does not justify a supported public AOT workflow.
The generated workload retired 3.219 times the boot-subtracted instructions of
pinned OTP. This is one recursive workload, not a general AOT speed claim, but
it provides no physical-work evidence for widening the product boundary.
Generated fallback controls, broader representative workloads, remaining
semantic certification, and quiet-host wall measurements are still required.
AOT therefore remains an internal generated-build implementation detail and
must not be combined with BootImage or wider application packaging on this
evidence.

## Method

The source tree was clean and used the integrated generated AOT measurement
rig. The canonical invocation was:

```console
PYTHONDONTWRITEBYTECODE=1 python3 scripts/perf-aot-generated.py \
  --repetitions 10 \
  --perf-repetitions 7 \
  --report <Cargo target>/perf-aot-generated/aot-generated-main-2026-07-30.json
```

The harness built the release CLI before the measured region, created the
explicit `aot_probe-1.0.0` application around the committed
`rec_mutual.beam`, performed one clean generated build and one locked warm
build, and then ran the retained executable. Every generated correctness,
readiness, and counter process had OTP root, archive, BootImage, and ZIP-policy
overrides removed. OTP retained the maintainer environment and ran with
`+S 1:1 +sbwt none`.

The host was Linux 7.1.3 on an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. The
process could use CPUs 0-31 and every reported governor was `powersave`.
One-minute load average rose from 2.13 before the campaign to 14.76 afterward.
The host was therefore not quiet. Wall-time rows below are contended-host
smoke that proves the boundary runs; they are not latency or throughput
measurements.

The toolchain was rustc and Cargo 1.94.0, perf 7.1.1-1, and Erlang/OTP 29. The
fixture SHA-256 was
`6382a861e9c63846d5aa59021dab4d2db55ffe2b0cb6f858cd346e18eae52522`.

## Correctness And Artifacts

Both DREAM and pinned OTP returned `102334155`.

| Artifact | Bytes | SHA-256 |
| --- | ---: | --- |
| Retained AOT object | 20,568 | `13bbc2383e95de5b4bb7ac278e93e6a38810c2878ca814e9aa4f6c89f73fe155` |
| Canonical manifest | 1,560 | recorded through executable provenance |
| Application archive | 1,622 | recorded through generated inventory |
| Generated executable | 117,873,144 | `b2a3658fb12bb0ccb089062087f3aa7b146ff4c24df49753b0e5bf8bb39efcfe` |

These are exact absolute sizes for this generated subject. There is no matched
no-AOT generated executable in this campaign, so the executable size is not an
AOT overhead estimate.

## Instructions

Counts are `instructions:u` repeated seven times through `perf stat`. Every
event ran 100% of the time. The greatest perf-reported relative standard
deviation was 0.02%.

| VM and boundary | Instructions | Boot share |
| --- | ---: | ---: |
| Generated executable boot | 88,180,168 | 0.225% of workload total |
| Generated executable workload | 39,232,875,853 | |
| Generated executable, boot-subtracted | 39,144,695,685 | |
| Pinned OTP boot | 734,508,852 | 5.696% of workload total |
| Pinned OTP workload | 12,895,465,985 | |
| Pinned OTP, boot-subtracted | 12,160,957,133 | |

The generated-to-OTP net instruction ratio is `3.2188827949`. This is a
physical-work ratio, not elapsed speed. The generated subject uses DREAM's
shipping default scheduler policy while OTP is pinned to one scheduler, so the
ratio includes each measured subject's scheduler work.

## Load-Qualified Observations

| Boundary | Median | MAD | Range |
| --- | ---: | ---: | ---: |
| Spawn to `READY=1` | 44.759 ms | 2.366 ms | 37.832-54.700 ms |
| RSS at readiness | 276,534 KiB | 8,390 KiB | 260,220-305,128 KiB |
| Minor faults at readiness | 3,293.5 | 111 | 3,144-3,847 |
| Major faults at readiness | 0 | 0 | 0-6 |

The clean generated build took 80.222 seconds and the locked no-change rebuild
took 0.586 seconds. Each has one sample. Host contention and the single-sample
design make both build rows smoke only.

RSS and faults are Linux procfs observations taken exactly at `READY=1`, before
the harness terminates the process. They are useful diagnostics for this
subject, not portable limits or comparative AOT overhead without a matched
fallback executable.

## Product Boundary

This campaign supports a bounded hold:

- keep AOT private and absent from user-facing capability claims;
- do not widen target support or combine AOT with BootImage or application
  packaging;
- add matched generated fallback subjects before attributing executable size,
  startup, RSS, faults, or build cost to AOT;
- expand stable instruction evidence beyond one recursive fixture; and
- run wall-time rows on a quiet host before making latency or build-time claims.

The [canonical schema-v1 report](aot-generated-2026-07-30.json) retains all ten
ordered readiness/resource samples, counter variability, exact artifacts,
toolchain, host load, environment limitations, and source provenance. Its
SHA-256 is
`6f8951845612909b9fc9ef06aab9d08386667decea38e3e2e5e7a79e39e7da4c`.
