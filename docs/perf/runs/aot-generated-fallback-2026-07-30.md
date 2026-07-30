# Matched generated AOT control: 2026-07-30

The clean A4 campaign compared the retained-AOT generated executable with a
matched ordinary generated fallback executable. The fallback was built from
the same ejected project with only the static catalog and link plan replaced
by valid empty forms. Application and runtime archives, Cargo dependencies and
features, release profile, generated main, workload, and normal dynamic JIT
policy remained matched.

On `rec_mutual:mf(40)`, retained AOT used `2.496944` times the
boot-subtracted user instructions of generated fallback. It also added exactly
26,216 bytes to the generated executable. The instruction result is stable
physical-work evidence for this fixture, not an elapsed-speed or general
workload claim. It provides no basis for widening AOT beyond its internal
generated-build boundary.

## Method

The source tree was clean and used the integrated matched-control measurement
rig. The canonical invocation was:

```console
PYTHONDONTWRITEBYTECODE=1 python3 scripts/perf-aot-generated.py \
  --repetitions 10 \
  --perf-repetitions 7 \
  --report <Cargo target>/perf-aot-generated/aot-fallback-clean-2026-07-30.json
```

The harness performed one clean generated build and one locked warm build. It
then built the fallback control from the exact ejected project and alternated
ten AOT/fallback readiness pairs. Every generated correctness, readiness, and
counter process had OTP root, archive, BootImage, and ZIP-policy overrides
removed. OTP retained the maintainer environment and ran with
`+S 1:1 +sbwt none`.

The clean source revision and exact fixture digest are retained in the raw
report. Later source changes are not relabeled as part of this campaign.

The host was Linux 7.1.3 on an AMD Ryzen AI MAX+ 395 with 32 logical CPUs. The
process could use CPUs 0-31 and every reported governor was `powersave`.
One-minute load average rose from 8.01 before the campaign to 14.98 afterward.
The host was loaded, so all wall-time and RSS rows are diagnostic smoke rather
than comparative performance claims.

The toolchain was rustc and Cargo 1.94.0, perf 7.1.1-1, and Erlang/OTP 29.

## Correctness and Artifacts

Retained-AOT DREAM, fallback DREAM, and pinned OTP all returned `102334155`.

| Artifact | Retained AOT | Fallback | AOT delta |
| --- | ---: | ---: | ---: |
| Generated executable | 117,873,112 B | 117,846,896 B | 26,216 B |
| Retained AOT object | 20,536 B | 0 B | 20,536 B |

The retained executable SHA-256 is
`92c112647711f8ab3e38c4e1428acc0330f86e6d3f6fe41c27dd7f4d1dd9ce3d`.
The fallback executable SHA-256 is
`5758832d1ce90530f65679c2491c78607a77a247e616bbaa1b7fdfa612dc09d0`.
The executable delta is an exact artifact result for this matched subject.

## Instructions

Counts are `instructions:u` repeated seven times through `perf stat`. Every
event ran 100% of the time. The greatest perf-reported relative standard
deviation was 0.08%.

| VM and boundary | Instructions | Boot share |
| --- | ---: | ---: |
| Generated retained-AOT boot | 88,168,015 | 0.224% of workload total |
| Generated retained-AOT workload | 39,332,049,554 | |
| Generated retained-AOT, boot-subtracted | 39,243,881,539 | |
| Generated fallback boot | 88,067,427 | 0.557% of workload total |
| Generated fallback workload | 15,804,831,631 | |
| Generated fallback, boot-subtracted | 15,716,764,204 | |
| Pinned OTP boot | 734,778,545 | 5.698% of workload total |
| Pinned OTP workload | 12,895,594,077 | |
| Pinned OTP, boot-subtracted | 12,160,815,532 | |

The retained-AOT to fallback net instruction ratio is
`2.496944092920362`. The retained-AOT to OTP net ratio is
`3.227076460105291`. These are physical-work ratios, not elapsed-speed
ratios. The generated subjects use DREAM's default scheduler policy while OTP
is pinned to one scheduler.

## Loaded-host observations

| Boundary | Retained AOT | Fallback |
| --- | ---: | ---: |
| Ready median (MAD) | 51.464 ms (3.672) | 53.548 ms (3.031) |
| Ready range | 40.195-63.368 ms | 45.069-75.588 ms |
| RSS median (MAD) | 102,528 KiB (17,062) | 124,756 KiB (37,134) |
| RSS range | 85,040-199,764 KiB | 86,492-190,692 KiB |
| Minor-fault median | 6,824.5 | 6,603.5 |
| Major-fault median | 0 | 0 |

The high host load and wide RSS spread prohibit attributing startup time or RSS
differences to AOT. These rows only show that both matched executables reached
the real readiness boundary and yielded procfs observations.

The clean generated build took 87.576 seconds and the locked warm build took
1.295 seconds. Each has one sample. The fallback control setup took 0.871
seconds, but that is an attribution step rather than a product build-time row.
All three wall values remain loaded-host smoke.

## Product boundary

This matched campaign supports a bounded hold:

- keep AOT private and absent from user-facing capability claims;
- treat `2.496944` as one fixture's stable physical-work ratio, not a
  universal speed result;
- retain 26,216 bytes as the exact executable cost for this matched subject;
- make no AOT startup, RSS, or build-time claim from the loaded host; and
- expand stable matched instruction evidence before revisiting the product
  boundary.

The [canonical schema-v2 report](aot-generated-fallback-2026-07-30.json)
retains all ordered readiness/resource samples, counter variability, exact
artifacts, toolchain, host load, limitations, and clean source provenance. Its
SHA-256 is
`f9e5607e5056223ab5bc03a6ea56f5fcf2d2523fbd8673e491e9d2479cfbb44b`.
