# Native parent storage

Quiet-refill validation and zero-capacity parent banks reduce whole-command
child CPU by 2.081% and user-mode instructions by 2.633% on the recursive
cross-module native consumer. All seven paired CPU comparisons improve.
This qualifies the combined change beyond ready-callee admission; it does
not isolate the contribution of either change or establish historical recovery.

## Products and method

Both executables are ordinary default-feature CLI release builds, using
`CARGO_BUILD_JOBS=2 cargo build --release -p dreamvm-cli`, Rust 1.95.0 and
erly `5f1f01c08dc2b72d8aa4e69e57e91d69a022487e`. The default CLI allocator
is jemalloc. No observation feature,
profile override or extra `RUSTFLAGS` is enabled. Cargo.lock hashes match.

| Product | DREAM source | Executable SHA-256 |
| --- | --- | --- |
| Baseline | `ad30255ed6d1af054b9edecd2c80d14dbd35a4bc` | `c6c03a7e6e86bf6c76fbcc6ee7f12aca831d9113f6c17daf61e0e8f0d7cc9f01` |
| Candidate | `e0e43c50b75cd327424bd3f795131dc6dfd88326` | `0bd4224a7d5c29b82c357e897a8b75b52adfd6b2f42ccbff397b08586632a6eb` |

The baseline already includes ready native calls. The candidate skips a
redundant pre-entry parent walk during an unchanged, verified quiet refill
and selects zero parent capacity for packets with no emitted parent pushes.
Recursive packets retain their configured bound. Actual machine entries,
mixed acyclic and recursive packets, refusal, trace and post-machine
validation have separate focused semantic tests.

The target uses the same committed `jit_nested_external_a` and
`jit_nested_external_b` fixtures and pinned-OTP driver as the
[ready-call comparison](native-ready-calls-2026-10-20.md): 5,000 rounds at
depth 16, exact output `80000`. Wrappers verify every output and digest.
Each campaign runs two warmups, seven A/A pairs and seven interleaved A/B
pairs through `scripts/perf-fixed-compare.py`. Hardware counters include the
observation wrapper; wait4 child CPU and peak RSS include setup and teardown.

Timing is serialized on CPU 8 of an AMD RYZEN AI MAX+ 395, with SMT sibling
24 and the powersave governor. Root-owned SDK compilation is suspended at a
compiler-only boundary throughout measurement; its processes remain stopped,
not running. No tests, builds, formatters or fixture compilation run during
timing. Agents continue source work, and compilation resumes afterward.
One-second host observations show 3.720% aggregate activity, 86.130% on CPU 8
and 0.000% on sibling 24 during the target campaign.

The [raw artifact](native-parent-storage-2026-10-21.json.zst) retains frozen
product manifests, commands, wrappers, fixture sources and bytes, every
sample, host observations, the build hold record and harness sources. It
also retains both controls below. Executables remain in the frozen local
product directories; their hashes identify the measured files.

## Results

| Metric | Baseline median | Candidate median | Change | A/A change |
| --- | ---: | ---: | ---: | ---: |
| Instructions | 3,771,464,586 | 3,672,172,803 | -2.633% | +0.001% |
| Cycles | 1,708,855,116 | 1,675,277,060 | -1.965% | +0.037% |
| Child CPU, ms | 362.925 | 355.373 | -2.081% | +0.002% |
| Peak RSS, KiB | 114,124 | 114,188 | +0.056% | +0.084% |

CPU ranges overlap slightly: 358.433-368.189 ms versus 350.552-359.069 ms.
The median paired CPU change is -2.199%, with a 95% bootstrap interval of
-2.477% to -2.081%. The A/A paired median is -0.399%, with an interval of
-0.778% to +1.252%. Intervals use 5,000 resamples, seed 20261021 and sorted
order statistics 125 and 4874, zero based. RSS ranges overlap; no footprint
saving is established.

## Controls and limits

The unchanged 5,000,000-round `jit_callext_a:run/2` control returns
`12500002500000`. Its tiny `add/2` callee is deliberately declined by native
nomination policy. Child CPU changes from 236.923 to 233.411 ms (-1.482%),
cycles -1.340% and instructions +1.203%; A/A CPU changes +0.225%. CPU
ranges overlap. Record the instruction increase on this ordinary path;
the timing difference does not qualify a ready-call improvement.

The committed naive recursive `fib:fib/1` control computes `fib(37)` and
returns exactly `24157817`. Child CPU changes from 226.312 to 225.395 ms
(-0.405%), cycles -0.311% and instructions -0.466%; A/A CPU changes
-0.964%. Its paired CPU median is +0.062%, with a bootstrap interval of
-2.443% to +1.069%. No CPU improvement is established for this control.

Retain the combined parent changes for the clear gain on their actual
consumer, with the ordinary-path instruction cost recorded. These are
whole-command measurements, not isolated machine time. They do not establish
allocation savings, broader generated coverage, exact OTP reductions from
timing, or recovery of the original benchmark basket. Do not multiply this
ratio by earlier campaign gains.
